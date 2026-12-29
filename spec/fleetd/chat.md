# fleetd/chat

## Purpose

Daffy's own chat: the operator DMs an agent, opens a room with several
agents, or replies in a thread, and every message lives in `fleet.db` and
reaches each recipient's inbox. It replaces Slack (`pl-112b69`): no app per
agent, no OAuth, no webhook, no third-party service. The web UI on port 8000
is the medium, and `/chat/*` is where a person reads and writes it.

## Data

### Tables

In `fleet.db` (`fleetd/supervision.md`), one `Schema` in the chat feature:

```sql
CREATE TABLE chat_rooms (
  slug        TEXT PRIMARY KEY,        -- `[a-z0-9-]+`, e.g. `daffy`, `ops`
  title       TEXT NOT NULL,           -- shown in /chat; the slug by default
  created     INTEGER NOT NULL,
  created_by  TEXT NOT NULL            -- `dashboard:<email>`, or `operator` from the socket
);

CREATE TABLE chat_members (            -- the member agents of a room; a DM has no row
  room   TEXT NOT NULL REFERENCES chat_rooms(slug),
  agent  TEXT NOT NULL REFERENCES agents(name),
  added  INTEGER NOT NULL,
  PRIMARY KEY (room, agent)
);

CREATE TABLE chat_messages (
  id          INTEGER PRIMARY KEY,     -- MessageId: the only ordering, one sequence for the fleet
  conv        TEXT NOT NULL,           -- `dm:<agent>` or `room:<slug>`
  thread_root INTEGER REFERENCES chat_messages(id),  -- NULL: a top-level message
  sender      TEXT NOT NULL,           -- JSON {"kind": "operator"|"agent"|"external", "id": …}
  body        TEXT NOT NULL,           -- JSON StoredBody
  idem_key    TEXT NOT NULL UNIQUE,    -- O22
  at          INTEGER NOT NULL
);
CREATE INDEX chat_messages_conv ON chat_messages(conv, id);

CREATE TABLE chat_blobs (              -- the index of the bytes on disk
  hash    TEXT PRIMARY KEY,            -- `sha256:<64 hex>` of the bytes
  name    TEXT NOT NULL,               -- the file name the uploader gave
  mime    TEXT NOT NULL,
  bytes   INTEGER NOT NULL,
  stored  INTEGER NOT NULL
);

CREATE TABLE chat_reads (              -- one operator's read cursor per conversation
  operator  TEXT NOT NULL,
  conv      TEXT NOT NULL,
  through   INTEGER NOT NULL,          -- MessageId
  at        INTEGER NOT NULL,
  PRIMARY KEY (operator, conv)
);
```

- Blob bytes are files under `<data>/chat/<hh>/<hash>`, not rows, where `hh`
  is the first two hex digits of the digest: one
  message may carry 10 files of 20 MB. `chat_blobs` is their index and
  `fetch_blob` their only reader.
- `chat_messages.body` is `{"live": {"text": "…", "blobs": ["sha256:…"]}}`,
  or `{"redacted": {"by": "…", "at": 0}}` ("StoredBody and redaction").
- `conv` is the conversation's key: `Conversation::Dm(agent)` is
  `dm:<agent>`, `Conversation::Room(slug)` is `room:<slug>`. A DM has no row
  of its own: it exists when its first message does.
- There is no membership table for people. Everyone who can open `/chat` is
  an operator, and an operator sees every conversation (P12, invariant 6).
- Nothing here is Slack's. Slack's tables are `fleetd/slack.md`, and Release
  2 deletes them ("Port 8001 and the two releases").

### Inbound queue

The queue is its own transport, not Slack's (`InboundKind`): its own module
in fleetd and its own task in agentd (`agentd/channels/web.md`, "Inbound").
This section is its owner; `fleetd/slack.md`, "Inbound queue" becomes a
pointer to it.

```sql
CREATE TABLE inbound (                 -- the queue: one row per delivery, kind-tagged
  id        INTEGER PRIMARY KEY,
  agent     TEXT NOT NULL REFERENCES agents(name),
  kind      TEXT NOT NULL,             -- the item's family: `chat`, `dashboard`, `procedure`; `slack` in Release 1
  item      TEXT NOT NULL,             -- JSON, see below
  received  INTEGER NOT NULL
);
CREATE INDEX inbound_agent ON inbound(agent, id);
```

- `kind` is the item's inbox family: `chat` (this file), `procedure`
  (`fleetd/procedures.md`, "Notify"), `dashboard` (the dashboard channel's
  send box, `fleetd/dashboard.md`, "The dashboard channel", whose item shape
  is unchanged), and `slack` in Release 1 (`fleetd/slack.md`, "Inbound
  queue"). `InboundKind` names the two kinds the chat cutover brings and
  keeps, `Chat` and `ProcedureNotice`; the `slack` kind goes with Slack in
  Release 2.
- `GET /v1/inbound?wait=<seconds>` → `200 {items, agents}` | `204`, and
  `POST /v1/inbound/ack {ids}` → `200`.
  - `204`: no item within `wait`, or fleetd's stop started
    (`fleetd/supervision.md`, "Stop").
  - fleetd knows the agent from `X-Exedev-Source-Vm`. Each agent gets only
    its own rows, oldest first, up to 100.
  - A row is deleted only by its agent's ack (R15). A request after a crash
    gets the row again.
- A `chat` item:

  ```json
  {
    "msg": 412,
    "conv": "room:daffy",
    "room": "daffy",
    "thread": 398,
    "sender": {"kind": "agent", "id": "ci", "name": "ci"},
    "addressed": "mention",
    "text": "the build is green",
    "blobs": [{"hash": "sha256:…", "name": "shot.png", "mime": "image/png", "bytes": 81234}]
  }
  ```

  `room` is present for a room and absent for a DM; `thread` only in a
  thread. `sender.kind` is `operator`, `agent` or `external`.
- `agents` maps each fleet agent's name to its VM: `{"pm": {"vm": "…"}}`. The
  adapter uses it for `allow_from = ["agents"]`. It is only in a 200.
- Enqueueing is in the same transaction as the write that causes it: a
  message and its deliveries commit together, or neither does (invariant 1).

### Sender (O15)

`Sender` is what fleetd verified, never what a message says:

| caller | `Sender` | verified by |
|---|---|---|
| the browser (`/chat/*` forms) | `Operator(id)` | `fleetd/auth.md`: an exe.dev login that is an operator, or a read-only one |
| `daffy fleet send`, on the fleet VM | `Operator(id)` | the control socket's peer uid is `--operator` (`fleetd/supervision.md`, "Commands (CLI on the fleet VM)") |
| an agent (`POST /v1/chat/send`) | `Agent(name)` | `X-Exedev-Source-Vm`, which the edge sets and an agent cannot (`fleetd/auth.md`, "Caller") |
| an external app | `External(id)` | its `App` secret (`plans/self-hosted`); not built |

A text that claims `sender: operator`, or names another agent, changes
nothing.

`ChatCaller` is the sort of a post's caller, and `may_post` is the one place
that turns it into a `Sender`:

| `ChatCaller` | `may_post` |
|---|---|
| `Operator { id, read_only: false }` | `Ok(Sender::Operator(id))` |
| `Operator { read_only: true }` | `Err(SendRefused::ReadOnlyOperator)` |
| `ControlSocket` | `Ok(Sender::Operator(OperatorId))` |
| `Agent(a)` | `Ok(Sender::Agent(a))` |
| `ExternalApp { id, can_write: true }` | `Ok(Sender::External(id))` |
| `ExternalApp { can_write: false }` | `Err(SendRefused::ReadOnlyOperator)` |

No credential makes an `ExternalApp` caller today: `fleetd/auth.md` sorts it
as `Stranger` or `Anonymous` and answers before any route runs, so the
variant is for `plans/self-hosted` and adds no refusal code.

### IdemKey (O22)

An agent's send uses the step's key, `<agent>/<epoch>/<step_id>`
(`core/step.md`), so a rerun posts one message. A person's post has no step,
so it makes one: `operator/<msg_id>`, where `msg_id` is 16 random bytes, hex,
made when the form is rendered and sent back with it. A retry sends the same
`msg_id`, and the browser's resubmit of one form is one message.

`chat_messages.idem_key` is `UNIQUE`: the second post of a key stores
nothing, delivers nothing, and answers the first message's id. `verify(key)`
is the adapter's question, "did this key commit?", answered from
`chat_messages` by `idem_key`.

### Conversation, Place, Delivery

```rust
enum Conversation { Dm(Agent), Room(RoomId) }        // `dm:<agent>`, `room:<slug>`
struct Place { conversation: Conversation, thread: Option<MessageId> }

struct Delivery { agent: Agent, addressed: Addressed, wake: Wake }
enum Addressed { Dm, Mention, Broadcast, Thread, Ambient }
enum Wake { Now, Defer }
```

- A DM is 1:1 between the operator and one agent. An agent's message in its
  own DM is for the operator: it is stored, the operator sees it, and it
  wakes no agent ("Route", self-delivery).
- A room is shared by its member agents and the operator. An operator
  creates it and sets its members; an agent cannot
  (`RoomRefused::ReadOnlyOperator`: a room is the operator's).
- A thread is a top-level message plus every message whose `thread_root` is
  its id. A thread belongs to the people and agents in it (S3).

### Rooms

`create_room(slug, members, caller)` and `set_room_members(room, members,
caller)`, both refused with `RoomRefused`:

| refusal | when |
|---|---|
| `InvalidSlug` | `slug` is not `[a-z0-9-]+` |
| `AlreadyExists` | a `chat_rooms` row has that slug (`create_room` only) |
| `UnknownRoom` | no such room (`set_room_members` only) |
| `UnknownAgent` | a member is not a name in `agents` |
| `ReadOnlyOperator` | the caller is not an operator |

A new room is in `/chat` at once, and each member agent has `chat:<slug>` in
its allowed addresses from then on. A removed member loses the room as an
address and gets no new delivery; the messages it already received stay in
its log.

### Route

`route(place, sender, room_members) -> Vec<Delivery>` is pure, and it is the
only place that decides who gets a message.

For `Dm(agent)`: one delivery, `Addressed::Dm`, `Wake::Now`. None when the
sender is that agent.

For `Room(_)`, `room_delivery(sender, has_thread, ctx)` for each member, in
this order:

| rule | result |
|---|---|
| the sender is this agent | none: an agent is never delivered its own message |
| `ctx.mentioned` | `Mention`, `Wake::Now` |
| `ctx.broadcast` | `Broadcast`, `Wake::Now` |
| `has_thread` and `ctx.in_thread` | `Thread`, `Wake::Now` |
| no thread: a top-level room message | `Ambient`, `Wake::Defer` (S3) |
| a thread the agent is not in | none |

- `mentioned` is true when the text holds `@<agent>` for that member.
  `broadcast` is true when the text holds `@all`, for every member.
- `in_thread` is true when the agent posted in the thread or was delivered an
  item of it.
- `Ambient` costs no model call: the agent reads it in the envelope of its
  next wake, and `channels.ambient_wake` is the debounce
  (`core/inbox.md`, "Ambient items"). `Defer` is the only difference: the row
  is stored and delivered the same way, with `ambient: true` for the adapter.
- No loop guard between agents (S6): the budget is the backstop.

### post

`post(place, caller, body, key, at) -> Result<MessageId, SendRefused>`, in
one transaction:

1. `may_post(caller)`: `ReadOnlyOperator` refuses here.
2. Every blob is a stored `chat_blobs` row, at most 10 per message and at
   most 20 MB each (`check_attachments`, "Attachments").
3. The text is not empty (`Empty`) and at most `chat.max_text` bytes
   (`TooLong`).
4. The conversation exists: a room is a `chat_rooms` row (`UnknownTarget`
   for a caller that is not the browser; a page is 404).
5. Insert `chat_messages`. A duplicate `idem_key` rolls back and answers the
   existing id.
6. `route`, then one `inbound` row per `Delivery`, with `kind = "chat"`.
7. Wake the readers' long polls and the `/chat/*` streams.

### Attachments

- Limits: at most 10 files per message, each at most 20 MB
  (`MAX_ATTACHMENTS`, `MAX_BLOB_BYTES`), the same as `send`
  (`core/channels.md`, "send tool"). `check_attachments(sizes)` answers
  `AttachRefused::TooManyFiles` or `AttachRefused::TooLarge`.
- Content-addressed: the `sha256` of the bytes names the blob, so one image
  sent twice is stored once and a retried upload stores nothing new.
- An agent uploads over the peer integration, `POST /v1/chat/blob` (the raw
  bytes, with `Content-Type` and `X-Daffy-Filename`). An operator uploads
  with `multipart/form-data` on `POST /chat/dm/<agent>/blob` or
  `POST /chat/rooms/<room>/blob`. No external upload host: the VM holds no
  credential (R1) and a file never leaves the fleet (P6).
- Served same-origin at `/chat/blobs/<hash>` (`blob_display(mime)`):

  | MIME | answer |
  |---|---|
  | `image/png`, `image/jpeg`, `image/gif`, `image/webp` | `Content-Type: <mime>`, `Content-Disposition: inline`, drawn as `<img>` (`BlobDisplay::InlineImage`) |
  | every other type, `image/svg+xml` included | `Content-Type: application/octet-stream`, `Content-Disposition: attachment; filename="<name>"` (`BlobDisplay::Download`) |

  Every blob answer carries `X-Content-Type-Options: nosniff` and the
  dashboard headers of `fleetd/auth.md` ("Response headers"). Same-origin is
  `'self'` in the CSP, so an inline image needs no exception, and a
  downloadable one is never rendered as a document: no HTML, no SVG, no
  script.
- The `filename` is the upload's name with `"`, `\`, CR and LF replaced, and
  it is never a path. The hash is the only key: a name cannot address a file.
- `sweep()` deletes a blob no live message names, with its file. It runs at
  fleetd's start and after each redaction: a blob no message names has no
  reader, and its bytes are the operator's.

### StoredBody and redaction (O16)

`StoredBody::Live(MessageBody)` holds the text and the blob hashes.
`StoredBody::Redacted { by, at }` replaces it in place: the row keeps its id,
its `conv`, its `thread_root` and its place in the order, so a thread's
parents and replies still resolve, and a redacted message still says who
wrote it and when.

`redact(message, by, at) -> Result<(), RedactRefused>`:

| refusal | when |
|---|---|
| `UnknownMessage` | no such `chat_messages.id` |
| `ReadOnlyOperator` | the caller is a read-only operator |

Then one transaction overwrites `body` with `Redacted`, appends a
`fleet_events` row `chat_redacted {msg, conv, by}`, and `sweep()`s the blobs
that no live message names. The page shows the message as `redacted by
<operator> at <time>`; its text is in no `fleet.db` row, no page and no
stream.

A message that an agent already received is in that agent's log too, and
`fleet.db` is not the only copy. So the answer to a redaction, on the page
and from the control socket's `chat_redact`, adds:

`redacted <msg> in fleet.db. Each agent that received it still has it in its
log: run daffy purge on <agents>.`

`daffy purge` is the operator's separate act on each agent
(`agentd/channels/cli.md`, "Socket", the `purge` op; O16), and the redact
form shows the same line before the operator confirms. fleetd cannot reach
an agent's log (`fleetd/dashboard.md`, invariant 5).

### Callers and routes

| caller | path | auth |
|---|---|---|
| the browser | `POST /chat/dm/<agent>`, `POST /chat/rooms/<room>`, `POST /chat/rooms/<room>/<thread>` | `fleetd/auth.md`, the `Origin` check |
| a script on the operator's side | `POST /chat/send {to, text, msg_id}` | as the browser: an operator's login and the `Origin` check |
| `daffy fleet send`, on the fleet VM | control socket op `chat_send {to, text, files, msg_id}` | the socket's peer uid |
| an agent | `POST /v1/chat/send {place, text, blobs, key}`, `POST /v1/chat/blob`, `GET /v1/chat/blob/<hash>`, `POST /v1/chat/verify {key}` | `X-Exedev-Source-Vm` |

The HTTP API is host-agnostic: it takes a `Place`, a body and a key, and
answers an id, so `daffy-tui`, a script or a later front end is one more
client of it. `POST /chat/send` is the same call for an operator's script
(files go first to a blob route, then their hashes into the post), and
`daffy fleet send` is the control socket's form of it, so the operator on
the fleet VM needs no HTTP client. `POST /v1/chat/send` answers
`{id, conv}` and refuses with `{error, code, hint}` as every `/v1` route does.

### /chat/* pages

`ChatRoute`, every body rendered as `TextRender::SafeMarkdown`:

| route | page |
|---|---|
| `/chat` | the DM list, the rooms list with unread counts, and create / manage rooms |
| `/chat/dm/<agent>` | one DM: its messages, its composer, its read cursor advanced |
| `/chat/rooms/<room>` | a room's top-level feed, its member list, its composer |
| `/chat/rooms/<room>/<thread>` | one thread: its root, its replies, its composer |
| `/chat/blobs/<hash>` | one attachment, inline or download ("Attachments") |

- Pages are server-rendered HTML from the dashboard's `ui` components, like
  every other page (`fleetd/dashboard-design.md`): the same frame, the same
  tokens, `check:dash-ui`, the same CSP, and a no-JS baseline (invariant 7).
  `dash.js` adds ergonomics only: Cmd/Ctrl+Enter sends, a submit does not
  reload, a pasted image becomes an attachment.
- The site bar's menu gains `Chat (n)`: `n` is the operator's unread
  messages, the sum over their conversations, left out when zero
  (`fleetd/dashboard.md`, "Chat (`/chat/*`)").
- Markdown is rendered on the server with zero raw HTML: paragraphs,
  headings, lists, fenced and inline code, emphasis, and links. Every text
  goes through `html::escape`, a link's `href` is `https:`, `http:` or
  `mailto:` and anything else renders as its own text, and a message body is
  never `Html::trusted`. A body in a feed is unclamped, unlike a dashboard
  message row (`dashboard.clamp_lines`).
- Live: each page has its stream, `<path>/stream`, as every page does
  (`fleetd/dashboard.md`, "Live updates"): `event: patch` with the rendered
  message fragment, and the cursor is the `chat_messages.id` it sent. A
  reconnect with `Last-Event-ID` resumes, and a message reaches an open page
  within 1 s of its commit.
- Unread: `chat_reads` is one cursor per operator per conversation, and the
  menu badge and each row's count come from it. Opening a conversation
  advances it to that conversation's newest message, in the same request as
  the render, or from the page's `dash.js` with `POST /chat/<conv>/read`.
- `ChatNotice::UnreadBadge` is the only notice. Chat is not coupled to
  exe.dev's `notify` integration: no push, no SMS, no third party. A
  host-agnostic push (Web Push) belongs to `plans/self-hosted`, later.

### Port 8001 and the two releases (O13)

`PublicPortRoute` is what the public listener serves:

| release | port 8001 | Slack | web chat |
|---|---|---|---|
| `Release::Expand` (Release 1) | `POST /slack/events/<agent>`, `GET /slack/oauth`, `POST /proc/<name>` | still mounted and working; legacy definition fields still parse | `/chat/*`, the decoupled queue, agent send and attachments |
| `Release::Contract` (Release 2) | `POST /proc/<name>` only | deleted: crates, routes, `daffy slack`, `trigger.slack`, Nix options, tests, specs | unchanged |

- Release 1 is expand: the queue is decoupled, `/chat/*` ships, and
  `tolerates_legacy_slack(Release::Expand)` is true, so a live definition
  with `channels.enabled = ["slack"]` or `operator.slack` still starts. One
  agent may run both `slack` and `web` while the operator migrates it.
- Release 2 is contract: Slack's code, routes, CLI, Nix options, tests and
  specs are deleted, and `/slack/*` is unmounted. Port 8001 keeps
  `POST /proc/<name>` (K14, Q9): `procedures/ci-failure.js` depends on it,
  and exe.dev makes one port of a VM public.
- `trigger.slack` goes with Slack and is not replaced: `ProcedureTrigger` is
  `Manual`, `Schedule`, `Agent`, `Url` and `Fleet`. No procedure uses a Slack
  trigger today, and an agent starts a run with `fleet.proc_run` (K9).

## Functions

- `post(place, caller, body, key, at) -> Result<MessageId, SendRefused>`.
- `verify(key) -> bool`.
- `create_room(slug, members, caller) -> Result<(), RoomRefused>`,
  `set_room_members(room, members, caller) -> Result<(), RoomRefused>`.
- `mark_read(operator, conversation, through)`, `unread(operator) -> Map`.
- `store_blob(caller, blob) -> Result<AttachmentMeta, AttachRefused>`,
  `fetch_blob(hash) -> Option<Blob>`.
- `redact(message, by, at) -> Result<(), RedactRefused>`, `sweep()`.
- `messages(conv, thread, before, limit) -> Vec<Stored>`: one page of a feed,
  newest last.
- Pure: `route(place, sender, members) -> Vec<Delivery>`,
  `room_delivery(sender, has_thread, ctx) -> Option<Delivery>`,
  `check_attachments(sizes) -> Result<(), AttachRefused>`,
  `blob_display(mime) -> BlobDisplay`,
  `may_post(caller) -> Result<Sender, SendRefused>`,
  `tolerates_legacy_slack(release) -> bool`,
  `public_port_routes(release) -> &'static [PublicPortRoute]`.

## Invariants

1. One post is one transaction: its `chat_messages` row and its `inbound`
   rows commit together, or neither does.
2. `chat_messages.idem_key` is unique: a retried post delivers no second
   message (O22), across a restart, a rerun and a second caller.
3. A message's `sender` comes from auth, never from its text (O15).
4. An agent's own message is never delivered to it.
5. A room message reaches a member agent only by the table of "Route", and an
   `Ambient` one never wakes it (S3).
6. Every conversation is readable by every operator: no two agents have a
   conversation an operator cannot open (P12).
7. Every `/chat/*` page renders with no script, escapes every value, and
   holds no raw HTML from a message.
8. A blob is served only by its hash, same-origin; an inline `<img>` only for
   png, jpeg, gif and webp; every other type is a download with
   `Content-Disposition: attachment` and `X-Content-Type-Options: nosniff`.
9. A redacted message keeps its id, its conversation, its thread and its
   place in the order, and its text is in no `fleet.db` row.
10. A blob no live message names is deleted at the next `sweep`.
11. A `GET` changes nothing (`fleetd/auth.md`, "Writes").
12. Chat makes no call to exe.dev's `notify` integration, and no message or
    file leaves the fleet's own hosts.
13. `POST /proc/<name>` answers on port 8001 in both releases.

## Failures

| Failure | Behavior |
|---|---|
| fleetd down | `/chat` is unreachable. `daffy fleet send` exits `fleetd_down`. An agent's `send` gives `Error`, and its step's `verify` answers `Unknown`. Nothing is stored. |
| Empty text | `Error`: `the message is empty. Write something.` No row. |
| Text over `chat.max_text` | `Error`: `the message is <n> bytes; the limit is <max>.` No row. |
| More than 10 files, or one over 20 MB | `Error` naming the file or the limit, and no message and no blob. The router refuses it before the adapter runs (`core/channels.md`, "send tool"). |
| A file that cannot be read | `AttachRefused::MissingOrUnreadable`: `cannot read <path>: <error>. Nothing was posted.` |
| An upload with no MIME and no usable name | `AttachRefused::UnsupportedType`: `cannot tell the type of <name>. Give the file its extension, or send the text without it.` |
| Unknown room | A page is 404 with the room list; an agent's send is `SendRefused::UnknownTarget`: `there is no room <room>. Rooms: <list>.` |
| An address the caller may not post to | `SendRefused::AddressNotAllowed` (`core/channels.md`, "Allowed addresses"). |
| The agent's running definition does not enable `web` | `SendRefused::ChannelDisabled`: `chat is not enabled for <agent>. Add "web" to channels.enabled in its definition.` No row. |
| A read-only operator posts | The auth layer's 403 `read_only` page, before any handler (`fleetd/auth.md`, "Writes"). |
| A read-only operator redacts | `RedactRefused::ReadOnlyOperator`. |
| One `msg_id` posted twice (a reloaded form) | One message; the second answer is the first id. |
| A blob's file is gone | 404: `no such attachment: <hash>.` The message's other blobs still render. |
| A redacted message's page | `redacted by <operator> at <time>`, with its sender and its time, and the reminder to run `daffy purge` on the agents that received it. |
| A stream drops | `live: disconnected`; `EventSource` reconnects with `Last-Event-ID`; no message is lost or shown twice. |
| The kill switch is on | Chat still stores and serves messages; no agent runs, so its deliveries wait. Every page shows the kill switch. |
| An agent VM is down | Its messages are stored and shown; its `inbound` rows wait for its next poll. |
| A message names an agent that is not in the room | Nothing special: `route` delivers to the room's members only, and a mention of a non-member is text. The composer's mention list is the room's members. |

## Tests

- Given one post with a key, then one `chat_messages` row, one `inbound` row
  per `Delivery`, and one id.
- Given the same post twice with one key, then one row, one delivery, and one
  id.
- Given a kill of fleetd after the commit and before the answer, when the
  caller retries, then `verify` answers true and there is one message.
- Given a DM from the operator to `pm`, then `pm` has one item,
  `addressed = dm`, `wake = Now`, source `chat:dm/pm`.
- Given `pm`'s own message in its own DM, then no agent has an item, and the
  operator sees the message.
- Given a room with agents `a`, `b` and `c`, when the operator posts a
  top-level message with no mention, then each of them has one item
  `addressed = ambient` with `ambient: true`, and none wakes.
- Given the same room and text with `@b`, then `b` is `mention`/`Now` and `a`
  and `c` are `ambient`/`Defer`.
- Given `@all` in a room, then every member but the sender is
  `broadcast`/`Now`.
- Given a thread that `a` is in and `b` is not, when the operator replies in
  it, then `a` is `thread`/`Now` and `b` gets nothing.
- Given a message from `a` in a room with `b`, then `a` has no item and `b`
  has one.
- Given a text that says `sender: operator`, then the item's `sender` is the
  agent that posted it.
- Given a post with a png and a pdf, then two `chat_blobs` rows and one
  message that names both hashes; `GET /chat/blobs/<png>` is `image/png`
  inline, and the pdf is `application/octet-stream` with
  `Content-Disposition: attachment` and `nosniff`.
- Given one file twice in one message, then one blob row and one file.
- Given 11 files, or one of 21 MB, then `Error` names the limit, and nothing
  is stored.
- Given an `image/svg+xml` upload, then it is a download, never an `<img>`.
- Given a body with `<script>alert(1)</script>` and
  `[x](javascript:alert(1))`, then the page shows the text and runs nothing,
  and the link is text.
- Given a redacted message in a thread, then its replies still render under
  their root, and no page holds its text.
- Given a redaction that leaves a blob unreferenced, then `sweep` deletes the
  row and its file.
- Given a room with no members, then a post stores one message and no
  `inbound` row.
- Given a read-only operator, then the composer is absent, and a `POST` is
  403 `read_only`.
- Given an open `/chat/rooms/daffy`, when an agent posts, then the page shows
  the message within 2 s.
- Given unread messages in two conversations, then `/chat`'s menu badge is
  their sum, and each conversation shows its own count; opening one clears
  its count and no other.
- Given Release 1 with a definition that enables `slack`, then
  `/slack/events/<agent>` still answers, and `POST /proc/<name>` answers.
- Given Release 2, then `/slack/events/<agent>` is 404, and
  `POST /proc/<name>` answers.
- Given the fleet VM, then a chat message causes no request to the `notify`
  integration.

## Config

No definition fields: an agent must not change how fleetd routes chat. The
adapter's own limits are `agentd/channels/web.md`, "Config". `chat.max_text`
is `daffy.fleet.chatMaxText` (default `64KB`), an option of the fleet role
beside `daffy.fleet.dashboardMaxText` (`fleetd/dashboard.md`, "NixOS
options").

## Not in scope

- The agent's side of the medium: `agentd/channels/web.md`.
- The pages' markup, tokens and components: `fleetd/dashboard-design.md`.
- Edits, deletes other than a redaction, reactions, typing indicators,
  presence, and read receipts for agents.
- Notices off the web UI (Web Push, email, a phone app): `plans/self-hosted`.
- `trigger.chat` for procedures: an agent calls `fleet.proc_run` (K9).
- Slack: `fleetd/slack.md`, until Release 2 deletes it.
