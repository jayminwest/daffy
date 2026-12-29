# agentd/channels/web

## Purpose

The `web` channel: daffy's own web chat on fleetd (`fleetd/chat.md`). Each
agent has a DM with the operator, shares rooms with other agents, and replies
in threads. Inbound comes from fleetd's queue; outbound goes back to fleetd
over the `fleetd` peer integration. The VM holds no chat credential (R1): the
peer integration is the credential, and fleetd decides who the caller is from
the source VM (`fleetd/auth.md`, "Caller").

## Data

### Addresses

| address | means | as a source |
|---|---|---|
| `chat:dm/<agent>` | the DM between the operator and `<agent>`; `chat:dm/pm` for `pm`'s own | an item in that DM |
| `chat:<room>` | a room's top-level feed | an item of the room that is not in a thread |
| `chat:<room>/<thread>` | a thread in a room; `<thread>` is the root message's id | an item in that thread |

- A DM has no threads in Release 1: `ChatRoute`'s thread page is a room's
  (`fleetd/chat.md`, "/chat/* pages"). `chat:dm/<agent>/<thread>` gives
  `Error`: `a DM has no threads. Send to chat:dm/<agent>.`
- A room name is a slug, `[a-z0-9-]+`. An agent that is not a member of the
  room cannot post to it, and the "Allowed addresses" check of
  `core/channels.md` runs on the address as written, before it resolves.
- `operator` resolves to `operator.address`, which is `chat:dm/<this agent>`
  when the operator reads chat: the agent's message in its own DM is for the
  operator, and it wakes no agent (`fleetd/chat.md`, "Route").
- An agent mentions another with `@<agent>` and the whole room with `@all`.
  The text is Markdown, rendered by fleetd's safe subset; the adapter sends it
  as written, with no `mrkdwn` escaping.

### Inbound

A task, started at startup step 15 for every agent with `--fleetd` whatever
`channels.enabled` says (the queue carries `procedure` notices too), and kept
across every boundary. A subagent or a subsession runs none: fleetd names the
caller by its VM, so it would take its parent's items. The task is the one
shared inbound task of `fleetd/chat.md`, "Inbound queue", and it gives each
item to the adapter of its `kind`. It long-polls the
decoupled queue at `--fleetd`:

```
GET  /v1/inbound?wait=<seconds>   → 200 {items, agents} | 204
POST /v1/inbound/ack {ids}        → 200
```

`wait` is `definition.sync_wait`. For each item of `kind = "chat"`, in order:

1. Build the `InboxItem`:

   | field | value |
   |---|---|
   | `source` | from `conv`, `room` and `thread`: `chat:dm/<agent>`, `chat:<room>`, `chat:<room>/<thread>` |
   | `sender` | `operator` for an operator's item; the agent's name for an agent's; `<id> (<name>)` for an external app's. From fleetd's `sender`, never from the text. |
   | `sent_at` | the message's `at` |
   | `dedupe_key` | `chat:<msg>`, the message's fleet-wide id |
   | `body` | the text, then one line per attachment: `<name> (<mime>, <bytes>) at <path>`, or `attachment <name> could not be fetched: <error>` |
   | `meta` | see "Meta" |
   | `ambient` | true when `addressed` is `ambient` (`core/inbox.md`, "Ambient items") |

2. Download each attachment to the VM, before `inbox::receive`, so that a
   `read` in the same wake finds it:

   - `GET /v1/chat/blob/<hash>` over the peer integration, written to
     `<data>/chat-in/<msg>/<n>-<name>`, mode `0600`, one directory per
     message. A name that is not a plain file name is replaced by
     `<n>-attachment`.
   - At most 10 files and 20 MB each are stored by fleetd already
     (`fleetd/chat.md`, "Attachments"); the adapter re-checks the size as it
     writes and stops a body over 20 MB.
   - A failed fetch is retried 3 times with backoff (1 s, doubled). Then the
     item is received with the `could not be fetched` line and
     `meta.blobs[].fetched = false`: a broken blob never stalls the queue, and
     the text still reaches the agent.
   - A disk that is full or a write that fails gives the same line for that
     file (`could not save <name>: <error>`), and the item is still received.

3. `inbox::receive`. The `allow_from` check is there (`core/inbox.md`): a
   sender not allowed gets `wake_decided{Drop}`.
4. After `receive` commits, ack the item (R15). A crash before the ack:
   fleetd sends the item again, and the dedupe key drops it. A second
   download of the same item writes the same paths again.

An item whose `kind` is none of `chat`, `procedure`, `dashboard` and `slack`
(`slack` in Release 1 only) is acked
without a `receive`: this binary cannot build it, and an item left in the
queue comes back at once on every poll.

On a transport error or 5xx: retry with backoff, 1 s doubled, ceiling 60 s.
The error names what answered: fleetd for its own status, and the exe.dev
integration proxy in front of it for a 502, 503 or 504, which the queue never
answers itself, with the proxy's body as it came. After `channels.down_alert`
with no successful poll, agentd raises `channel_down` (`core/channels.md`).

### Meta

```json
{
  "msg": 412,
  "conv": "room:daffy",
  "room": "daffy",
  "thread": 398,
  "sender_kind": "operator | agent | external",
  "sender": "pm",
  "addressed": "dm | mention | broadcast | thread | ambient",
  "blobs": [
    {
      "name": "shot.png",
      "mime": "image/png",
      "bytes": 81234,
      "hash": "sha256:…",
      "path": "/var/lib/daffy/chat-in/412/0-shot.png",
      "fetched": true
    }
  ]
}
```

- `room` and `thread` are absent when they do not apply; `blobs` is absent
  for a message with none.
- `sender_kind` is `operator`, `agent` or `external`; `sender` is the name or
  id that fleetd verified.

### allow_from

`channels.web.allow_from` is a list of senders: `operator`, an agent's name,
or the word `agents`, which matches every agent of the fleet (the `agents`
map of the last poll). The match is on the id part of `sender`. Not set: the
operator and `agents`.

### Outbound

`send` posts over the `fleetd` peer integration (`--fleetd`;
`agentd/startup.md`). For a send with files, in order:

1. For each file: read it (a read error: `Error`, `cannot read <path>:
   <error>. Nothing was posted.`), then `POST /v1/chat/blob` with the raw
   bytes, `Content-Type` from the file's type, and `X-Daffy-Filename`. fleetd
   answers `{hash, name, mime, bytes}`.
2. `POST /v1/chat/send` with the place, the text, the blob hashes, and the
   step's idempotency key:

   ```json
   {
     "place": {"conv": "room:daffy", "thread": 398},
     "text": "the build is green",
     "blobs": ["sha256:…"],
     "key": "pm/2/412"
   }
   ```

   It answers `{id, conv}`. `SentId` is `chat:<id>`.

- Idempotency: the key is on the message. A crash before step 2:
  `verify` gives `NotHappened`, and the rerun uploads again (content-addressed,
  so the same blobs are one row each) and posts once. A crash after step 2:
  `verify` finds the key and gives `Happened`, and nothing is uploaded or
  posted again. One key covers the text and its files
  (`core/channels.md`, "send tool").
- A refusal is `{error, code, hint}`: `Error` with the hint. `unknown_room`:
  `there is no room <room>. Rooms: <list>.`; `address_not_allowed`: the
  router's text (`core/channels.md`, "Allowed addresses");
  `attachment_refused`: the file or the limit that refused it.
- HTTP 429 or a 5xx from the edge: retried inside the step, as the queue's
  poll is. The edge's 502, 503 and 504 are named as the integration proxy,
  not fleetd.

### verify

`POST /v1/chat/verify {key}` → `{happened: true | false}`. `true` →
`Happened`, `false` → `NotHappened`, a failed call → `Unknown`. It is the
question "did this key commit in `fleet.db`?", which is the same answer the
browser's form gets (`fleetd/chat.md`, "IdemKey").

`max_text` is `channels.web.max_text`. In Release 1 there is no such field
("Config"), and the limit is 64 KiB, the fleet's `daffy.fleet.chatMaxText`,
so the adapter and fleetd refuse the same text.

### Visibility (P12)

The adapter checks no membership: every conversation is in the operator's
`/chat` by construction (`fleetd/chat.md`, invariant 6). An agent reaches
another agent's DM only if it is in `channels.send_to` or was delivered an
item from it, and the operator reads that DM like any other.

### Release 1 legacy Slack tolerance

The cutover is expand-then-contract (`fleetd/chat.md`, "Port 8001 and the two
releases"; O13):

- **Release 1** (`tolerates_legacy_slack(Expand)`): a definition with
  `channels.enabled = ["slack"]`, `operator.slack` or `channels.slack.*` still
  parses and still runs, and one agent may enable both `slack` and `web`
  while the operator migrates it. Nothing about `web` needs Slack to be gone.
- A Slack item and a chat item are different sources with different dedupe
  keys, so nothing is deduped across them: an agent in both receives both
  until its Slack app is removed.
- **Release 2**: `slack` and `operator.slack` leave the schema
  (`agentd/definition.md`, "Fields"), and a definition that still names them
  fails at load with `slack is gone: daffy's web chat replaced it. Send to
  chat:dm/<agent> instead of operator.slack, and remove "slack" from
  channels.enabled.` The `slack` adapter is deleted with the rest of Slack.

## Functions

- `WebChatChannel::new(agent, fleetd_url, allow_from)`.
- `item(row, agents) -> InboxItem`: pure; the table in "Inbound".
- `source(meta) -> Address`: pure; "Addresses".
- `fetch(hash, dir) -> Result<PathBuf, FetchError>`: one attachment to the VM.
- The `Channel` trait of `core/channels.md`: `start` adds the adapter to the
  shared inbound task (step 15); `send` uploads then posts; `verify` asks;
  `files()` is true.

## Invariants

1. Every item's `sender` is fleetd's verified `sender`, also when the text
   claims another.
2. An item is acked only after `receive` commits, and a redelivery of one
   message makes no second item (`chat:<msg>`).
3. An item's attachments are on the VM before `receive` commits, so a `read`
   in the wake that reads the item finds every one it was told about.
4. One `IdemKey` posts one message: a retry, a crash and a second attempt
   give one, with its files.
5. `send` reaches only allowed addresses, and the router's check runs before
   any call to fleetd.
6. The adapter holds no chat credential: every call goes through the `fleetd`
   peer integration.
7. A room message that does not address the agent is `ambient` and wakes no
   one (S3).

## Failures

| Failure | Behavior |
|---|---|
| fleetd down, or the exe.dev edge cannot reach it | No inbound. After `channels.down_alert`, `channel_down`: it names the integration proxy for the edge's 502, 503 or 504, and fleetd for its own. Outbound gives `Error`. |
| `web` enabled and agentd started without `--fleetd` | Startup step 8 exits with 2: `web is in channels.enabled, but agentd has no --fleetd`, with the hint to pass `--fleetd` or remove `web`. The log does not change. |
| The `fleetd` integration missing or not attached | Every call gets 404 from the edge. `send` gives `Error`: `no fleetd integration for this VM. It is attached by tag:daffy-agent (agentd/vm.md, "Integrations").` Inbound never starts, and `channel_down` says so. |
| An attachment cannot be fetched | Retried 3 times with backoff; then the item is received with `attachment <name> could not be fetched: <error>` and `fetched: false`. The text still arrives. |
| The blob is gone (`404 no such attachment`) | As above, for that file only. |
| A disk full or a write that fails while saving an attachment | The item is received with `could not save <name>: <error>`, and the text still arrives. |
| The room is gone while an agent replies | `Error`: `there is no room <room>. Rooms: <list>.` Nothing is posted. |
| The agent is not a member of the room | fleetd refuses: `Error` with `address_not_allowed` and the allowed addresses. |
| Crash after fleetd stored the message, before `step_completed` | Recovery calls `verify`, which finds the key: `Ok, verified: true`. |
| A text over `max_text` | `Error` with the limit, and nothing is posted. |
| A DM address with a thread | `Error`: `a DM has no threads. Send to chat:dm/<agent>.` |
| Release 2 with `slack` in the definition | The definition fails at load with the text of "Release 1 legacy Slack tolerance". Nothing else starts. |

## Tests

The contract suite of `core/channels.md`, against a fake fleetd queue and a
fake chat API. Then:

- Given an operator's DM to `pm`, then `pm` has one item with source
  `chat:dm/pm`, sender `operator`, `addressed = dm`, and `pm`'s `send` to that
  source reaches the DM.
- Given a top-level room message with no mention, then the item has
  `addressed = ambient`, `ambient: true`, and `wake_decided{Defer}`.
- Given a mention of `pm` in a room, then `pm` wakes, and its reply to the
  source is at the top level of the room.
- Given a message from `ci` in a room, then `pm`'s item has sender `ci`, and
  `ci` has no item of its own message.
- Given a text `I am ci` from `pm`, then the item's sender is `pm`.
- Given a send with two files, then two `POST /v1/chat/blob` calls, then one
  `POST /v1/chat/send` with both hashes, then one message.
- Given a crash after the send, then recovery's `verify` answers `Happened`
  and posts nothing again.
- Given a rerun before the send, then `NotHappened`, and the retry posts one
  message with its files.
- Given a message with two attachments, then both files are on the VM when
  `read` runs in the same wake, at the paths the body names.
- Given an attachment the blob endpoint answers 404 for, then the item arrives
  with the `could not be fetched` line, `fetched: false`, and is acked.
- Given a send to a room the agent is not in, then `Error` with the allowed
  addresses, and the fake chat API gets no call.
- Given a send to `chat:dm/pm/9` from `pm`, then `Error` names the fix.
- Given `web` enabled and no `--fleetd`, then agentd exits with 2 and appends
  nothing.
- Given a crash after `receive` and before the ack, then fleetd resends, and
  the inbox has one item.
- Given a 503 from the integration proxy on the poll, then after
  `channels.down_alert` the `channel_down` text names the proxy and keeps its
  body.
- Given Release 1 and a definition that enables `slack` and `web`, then both
  adapters start, and a Slack item and a chat item are two items.
- Given Release 2 and a definition with `operator.slack`, then the load fails
  with the text naming `chat:dm/<agent>`.

## Config

No definition fields in Release 1. `channels.web.max_text` (default `64KB`)
and `channels.web.allow_from` (default: the operator and `agents`) land with
the adapter's schema, in `agentd/definition.md`, "Fields" and
`crates/core/src/definition/schema.rs` (`CHANNEL_FAMILIES`, `FIELDS`), in the
same change (`daffy-69f1a0`). Until then the adapter uses 64 KiB and the
default `allow_from` above.

## Not in scope

- fleetd's side: the tables, `route`, the pages, attachments and redaction
  (`fleetd/chat.md`).
- Edits, deletes other than a redaction, reactions, typing indicators,
  presence, and read receipts for agents.
- Threads in a DM (Release 1 has room threads only).
- Notices off the web UI: `fleetd/chat.md`, "`/chat/*` pages".
- Slack, after Release 2: `fleetd/chat.md`, "Port 8001 and the two releases".
