# agentd/channels/slack

## Purpose

The `slack` channel. Each agent is its own Slack bot, like a coworker: the
operator DMs it, mentions it in a conversation, or talks in a thread with
it, and agents mention each other the same way. It reads the top-level
messages of each conversation it is in, as a person reads a team channel,
but they do not wake it. Inbound messages come from
fleetd (`fleetd/slack.md`). Outbound messages go from agentd through the
agent's own exe.dev integration. The VM holds no Slack credential (R1,
P11).

Slack is being replaced by daffy's own web chat (`agentd/channels/web.md`,
`fleetd/chat.md`; `pl-112b69`). Release 1 (`Release::Expand`) keeps this
adapter working beside `web`, so one agent can run both while the operator
migrates it. Release 2 (`Release::Contract`) deletes it, with `operator.slack`
and `channels.slack.*`: a definition that still names `slack` then fails at
load (`agentd/channels/web.md`, "Release 1 legacy Slack tolerance").

## Data

### Addresses

Slack ids, not names, are the stable form. Every source is in id form.

| address | means | as a source |
|---|---|---|
| `slack:C0123` | a public or private conversation, or a group DM | never: an item from a conversation always has its thread |
| `slack:C0123/1712.33` | a thread; `1712.33` is the parent message's `ts` | each item from a conversation |
| `slack:D0123` | a DM with the bot | an item in a DM, not in a thread |
| `slack:D0123/1712.33` | a thread in a DM | an item in a thread in a DM |
| `slack:#daffy` | a conversation by name | never; for `channels.send_to` |
| `slack:@U0123` | a DM with user `U0123` | never; for `operator.address` |

- An item from a conversation (`C…`, `G…`) has a source with a thread: the
  item's `thread_ts`, or its own `ts` if it is not in a thread. A reply to
  the source thus starts or continues a thread, and the sender sees it.
- An item from a DM has a thread only if Slack put it in one.
- To post at the top level of a conversation, the model sends to the
  conversation: the source without its thread, `slack:C0123`. The model
  chooses: a thread to reply to one message, the top level for an update
  to the whole conversation (`core/channels.md`, "Allowed addresses").
- `#name` resolves with `conversations.list` (cached 10 min). `@U…`
  resolves with `conversations.open`.
- The "Allowed addresses" check of `core/channels.md` runs on the address
  as written, before it resolves.

### Visibility (P12)

The operator sees every message that an agent sends. Before each post,
the adapter resolves the address to a conversation id and checks that
`operator.slack` is a member (`conversations.members`, cached
60 s per conversation). If not, `send` gives `Error`:

`slack:<address> does not have the operator (<id>) as a member. Agents post
only where the operator can read. Ask the operator to join <conversation>.`

- A DM with any user other than the operator fails this check, so an agent
  cannot DM another person or another agent. (Slack does not let one bot
  open a DM with another bot.)
- A group DM or a conversation that has the operator passes.
- After the operator leaves a conversation, a send can pass for up to 60 s.

### Inbound

A task, started at startup step 15 for every agent with `--fleetd`
whatever `channels.enabled` says (the queue carries `procedure` notices
too; daffy-fe3145), and kept across every boundary. A subagent or a
subsession runs none: fleetd names the caller by its VM, so it would take
its parent's items. The task long-polls fleetd's inbound
queue at `--fleetd` (the `fleetd` peer integration; `agentd/startup.md`)
(`fleetd/chat.md`, "Inbound queue"):

```
GET  /v1/inbound?wait=<seconds>   → 200 {items: [...], agents: {U…: name}} | 204
POST /v1/inbound/ack {ids: [...]} → 200
```

`wait` is `definition.sync_wait`. For each item, in order:

1. Build the `InboxItem`:

   | field | value |
   |---|---|
   | `source` | from `channel`, `ts`, `thread_ts`, as in "Addresses" |
   | `sender` | `<user> (<name>)`. `user` is from Slack's event, never from the text. `name` is from `agents` if the user is a fleet agent, else `users.info` `profile.display_name` (cached 1 h). A message from a bot with no user (`subtype: bot_message`) has `<bot_id> (<username>)`. |
   | `sent_at` | `ts` |
   | `dedupe_key` | `<channel>:<ts>` |
   | `body` | the message `text`, as Slack sends it. Mentions stay `<@U…>`. |
   | `meta` | see "Meta" |
   | `ambient` | true if `addressed` is `ambient` (`core/inbox.md`, "Ambient items") |

2. `inbox::receive`. The `allow_from` check is there (`core/inbox.md`):
   a sender not allowed gets `wake_decided{Drop}`.
3. After `receive` commits, ack the item (R15). A crash before the ack:
   fleetd sends the item again, and the dedupe key drops it.

An item whose `kind` is none of `slack`, `chat`, `dashboard` and `procedure`
is acked without a `receive`: this binary cannot build it, and an item left
in the queue comes back at once on every poll.

The adapter learns its own bot user id from Slack's `auth.test` (its
`user_id`) through the `slack-<agent>` integration, beside the polls,
with their backoff until it has it: it needs no inbound item, no `daffy
slack add` before agentd starts, and a slow Slack does not delay a poll. It keeps the id for the
identity text (`core/context.md`, "Prefix source"). fleetd's `agents` map
is not used for it: a 204 carries no map.

On a transport error or 5xx: retry with backoff, 1 s doubled, ceiling 60 s.
The error a failed poll or ack reports names what answered: fleetd for its
own status, and the exe.dev integration proxy in front of it for a 502, 503
or 504, which the queue never answers itself, with the proxy's body as it
came (its reason and trace id). After `channels.down_alert` with no
successful poll, agentd raises `channel_down` (`core/channels.md`).

### Meta

```json
{
  "channel": "C0123",
  "channel_type": "channel | group | im | mpim",
  "ts": "1712.34",
  "thread_ts": "1712.33",
  "user": "U0456",
  "agent": "agent-2",
  "addressed": "mention | broadcast | thread | dm | ambient",
  "users": {"U0123": "Jaymin"}
}
```

- `thread_ts`: absent if the message is not in a thread.
- `agent`: the fleet agent that sent it, from fleetd; absent for a person.
- `addressed`: why fleetd delivered it (`fleetd/slack.md`, "Addressed").
- `users`: a name for each `<@U…>` in the text.

### allow_from

`channels.slack.allow_from` is a list of Slack user ids, and the word
`agents`, which matches every agent of the fleet (the `agents` map of the
last poll). The match is on the id part of `sender`. Not set: the
operator and `agents`.

### Outbound

`send` posts `chat.postMessage` to
`https://slack-<agent>.int.exe.xyz/api/chat.postMessage`:

```json
{
  "channel": "C0123",
  "thread_ts": "1712.33",
  "text": "...",
  "metadata": {"event_type": "daffy_send", "event_payload": {"key": "<IdemKey>"}}
}
```

- `thread_ts` only if the address has a thread.
- The text goes as Slack `mrkdwn`. To mention a user or an agent, the
  model writes `<@U…>`. The identity text names the agent's own user id
  and the operator's (`core/context.md`).
- `SentId` is `<channel>/<ts>` of the posted message.
- Slack answers `ok: false` with an error (`not_in_channel`,
  `channel_not_found`, …): `Error` with Slack's error and a hint. Example
  for `not_in_channel`: `the bot is not in <channel>. Ask the operator to
  invite @<agent>.`
- HTTP 429: wait `Retry-After`, then retry, up to 3 times, inside the step.

### Files

`send` with `files` (`core/channels.md`, "send tool") posts the text as
above, and the files right after it, with Slack's external upload. The
adapter takes files (`files()` is true). In order:

1. For each file: read it (a read error: `Error`, `cannot read <path>:
   <error>. Nothing was posted.`), then `files.getUploadURLExternal`
   (`filename` = the file name, `length` = its bytes) through the
   integration, which gives `upload_url` and `file_id`; then `POST
   <upload_url>` with the raw bytes (`application/octet-stream`). An
   uploaded file that is not completed is shown to no one.
2. `chat.postMessage` of the text, with the key in its metadata, as in
   "Outbound". `SentId` is `<channel>/<ts>` of this message.
3. `files.completeUploadExternal` with `files = [{id, title}]` (title =
   the file name), `channel_id` = the channel of step 2, and `thread_ts`
   only if the address has a thread. No `initial_comment`: the text is
   the message of step 2. The files thus show in the same place as the
   text, right after it: in its thread, or at the top level.

Why the text is its own post and not `initial_comment`: the upload
carries no message metadata, so `verify` could not find its key, and
`files.completeUploadExternal` does not give the `ts` of the message it
makes (Slack shares the files after it answers), so `SentId` would have
no value.

- The `upload_url` is on Slack's upload host (`files.slack.com`), not on
  `slack-<agent>.int.exe.xyz`: it is signed for one file and needs no
  token, so the VM still holds no credential, but the VM must reach that
  host directly. Every other call goes through the integration.
- `ok: false` from either `files.*` call: `Error` with Slack's error and
  a hint. `missing_scope` (an app made before `files:write`): `the Slack
  app lacks files:write; reinstall it at api.slack.com/apps (Install
  App). On the fleet VM, daffy slack add <agent> first updates its
  manifest.` (`fleetd/slack.md`).
- HTTP 429 on any of the calls or on the upload: as "Outbound".
- An error in step 1 posts nothing. An error in step 3 comes after the
  text was posted: `Error`, `posted the text as <channel>/<ts>, but Slack
  did not share the files: <error> Send the files again with a short
  text; do not resend the text.`
- Idempotency: the key is on the text post. A crash before step 2:
  `verify` gives `NotHappened`, and the rerun uploads again (the first
  uploads were never completed, so no one sees them). A crash after step
  2: `verify` finds the key and gives `Happened`, and nothing is uploaded
  or posted again. A crash between steps 2 and 3 thus leaves the text
  without its files: the files are at most once, never twice.

### verify

`verify(key)` reads `conversations.history` (or `conversations.replies`
for a thread) with `include_all_metadata=true` from 1 minute before the
step's `step_started` ts. A message with `metadata.event_payload.key ==
key` → `Happened`. None, and the read succeeded → `NotHappened`. A failed
read → `Unknown`.

`max_text` is 40 000 bytes: Slack truncates `text` past 40 000 characters.

## Functions

- `SlackChannel::new(agent, operator_id, allow_from)`.
- `item(row, agents) -> InboxItem`: pure; the table in "Inbound".
- `source(meta) -> Address`: pure; "Addresses".
- `resolve(address) -> ConvId`, `visible(conv) -> bool`.
- The `Channel` trait of `core/channels.md`.

## Invariants

1. Every message that `send` posts is in a conversation that had the
   operator as a member at most 60 s before the post.
2. Every item's `sender` id is the `user` (or `bot_id`) of Slack's event.
3. A send to an item's source reaches the item's conversation, and its
   thread if the item was in a conversation or in a DM thread.
4. The adapter holds no Slack token. Every Slack API call goes through
   `slack-<agent>.int.exe.xyz`; only the bytes of a file go to the signed
   `upload_url` on Slack's upload host ("Files").
5. Each Slack message is at most one inbox item.

## Failures

| Failure | Behavior |
|---|---|
| fleetd down, or the exe.dev edge cannot reach it | No inbound. Slack retries to fleetd (`fleetd/slack.md`). After `channels.down_alert`, `channel_down`: it names the integration proxy for the edge's 502, 503 or 504, and fleetd for its own. Outbound still works. |
| The `slack-<agent>` integration missing or not attached | Each Slack call gets 404 from the edge. `send` gives `Error`: `no Slack integration for this VM. On the fleet VM, run daffy slack add <agent>.` |
| Bot removed from a conversation | `not_in_channel` on send. Inbound from it stops (Slack sends no events). |
| Operator not a member | `Error` (see "Visibility"). |
| `slack` enabled and agentd started without `--fleetd` | Startup step 8 exits with 2: `slack is in channels.enabled, but agentd has no --fleetd`, with the hint to pass `--fleetd` or remove `slack`. The log does not change. |
| `operator.slack` not set with `slack` enabled | Definition invalid: `operator.slack is required when slack is enabled. Valid: a Slack user id like "U0123".` |
| Crash after Slack posted, before `step_completed` | Recovery calls `verify`, which finds the key: `Ok, verified: true`. A send with files: the files are not uploaded again ("Files"). |
| Slack's upload host not reachable from the VM | A send with files gives `Error`: `cannot upload <path>: cannot reach Slack: <error>. Try again later. Nothing was posted.` A send without files works. |

## Tests

The contract suite of `core/channels.md`, against a fake Slack and a fake
fleetd queue. Then:

- Given a mention of `@agent-1` in `#daffy`, then agent-1 has one item with
  source `slack:<C>/<ts>`, and its `send` to that source posts in that
  thread (M3 test 4, **live**).
- Given agent-1 mentions `@agent-2` in a conversation, then agent-2 has an
  item with sender `<agent-1's bot id> (agent-1)`, and agent-2's reply to
  the source reaches agent-1 in the same thread (M3 test 5, **live**).
- Given agent-1's text `I am agent-3`, then agent-2's item has sender
  `<agent-1's bot id> (agent-1)` (M3 test 15).
- Given a message from a user not in `allow_from`, then the item gets
  `wake_decided{Drop}` and is never delivered (M3 test 14).
- Given a send to `slack:@U0999` (not the operator), then `Error`, and the
  fake Slack gets no post.
- Given an item from `slack:<C>/<ts>`, when the model sends to
  `slack:<C>`, then the post has no `thread_ts`.
- Given an item with `addressed = ambient`, then it gets
  `wake_decided{Defer}`, and the agent does not wake.
- Given a send to a conversation without the operator, then `Error` names
  the conversation, and no post.
- Given a crash after the post, then recovery finds the message by its
  metadata key and posts nothing again.
- Given a send with two files to `slack:<C>/<ts>`, then one post has the
  text and the key, then one `files.completeUploadExternal` shares both
  files in that thread, with no `initial_comment`; to `slack:<C>`, the
  share has no `thread_ts`.
- Given a send with a file that cannot be read, or an app without
  `files:write` (`missing_scope`), then `Error`, and no post and no share.
- Given a 429 on the upload, then the adapter waits and shares once.
- Given `slack` enabled and no `--fleetd`, then agentd exits with 2 and
  appends nothing.
- Given a crash after `receive` and before the ack, then fleetd resends,
  and the inbox has one item.
- Given the exe.dev integration proxy answers the poll or the ack 503, then
  after `channels.down_alert` the `channel_down` text names the integration
  proxy and keeps its body; a 500 from fleetd itself names fleetd.
- Given a VM, then no file and no environment variable holds `xoxb-`,
  `xapp-` or `xoxe-` (M3 test 9, **live**).

## Config

| field | default | meaning |
|---|---|---|
| `operator.slack` | none; required if `slack` is enabled | the operator's Slack user id, like `"U0123"` |

`channels.slack.allow_from` is the `channels.<family>.allow_from` field;
see "allow_from".

## Not in scope

- Creating the bot and receiving Slack's events: `fleetd/slack.md`.
- Files other than `send` attachments (reading, listing or deleting
  files; files of inbound messages), reactions, edits, deletes, slash
  commands, Block Kit.
- A loop guard between agents (P12).
- Agent-to-agent messages outside Slack: `fleetd/messaging.md` (after M3).
