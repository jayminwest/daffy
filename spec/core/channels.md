# core/channels

## Purpose

A channel connects an agent to one medium for messages: the local CLI,
daffy's web chat, the dashboard. Every channel has the same contract.
The model has one `send` tool for all of them. No part of Daffy outside a
channel adapter knows a medium.

## Data

### Channels

| family | adapter runs in | spec | milestone |
|---|---|---|---|
| `cli` | agentd | `agentd/channels/cli.md` | M0 |
| `web` | agentd; inbound through fleetd (P11) | `agentd/channels/web.md`, `fleetd/chat.md` | after M10 (`pl-112b69`) |
| `slack` | agentd; inbound through fleetd (P11) | `agentd/channels/slack.md`, `fleetd/slack.md` | M3; deleted in Release 2 of `pl-112b69` |
| `agent` | agentd, through fleetd | `fleetd/chat.md` (supersedes `fleetd/messaging.md`) | not built: `web` carries agent-to-agent messages |
| `dashboard` | agentd, through fleetd | `fleetd/dashboard.md` | M4 |
| `subagent`, `parent` | agentd, over the other agentd's socket (A14) | `core/children.md`, "Parent link" | M7 |

A new channel is a new adapter and a new row. It is not a new tool, so the
tools array does not change.

Slack's own channels are "Slack conversations" in this spec, the name in
Slack's API. "Channel" means only a Daffy channel.

`web` is daffy's own medium: a DM with one agent, a room with several, and
threads in a room (`fleetd/chat.md`). Every conversation is in the operator's
web UI, so P12 holds by construction and no separate `agent` channel is
needed. Slack and `web` both exist during Release 1 of the cutover
(`fleetd/chat.md`, "Port 8001 and the two releases"; O13).

### Address

An address names where a message goes. It uses the same form as a source:
`<family>`, `<family>:<detail>` or `<family>:<detail>/<thread>`.

| address | means |
|---|---|
| `cli` | the local CLI |
| `agent:pm` | the agent named `pm` |
| `agent:pm/412` | a reply in a thread with `pm` |
| `chat:dm/<agent>` | the DM between the operator and `<agent>` |
| `chat:<room>` | the top-level feed of a room |
| `chat:<room>/<thread>` | a thread in a room |
| `slack:#daffy` | a Slack conversation |
| `slack:C0123/1712.33` | a thread in a Slack conversation |
| `slack:@U0123` | a Slack direct message |
| `dashboard` | the dashboard |
| `subagent:lead` | the subagent `lead` of this agent (M7) |
| `parent` | in a subagent: its parent (M7) |
| `operator` | the value of the definition's `operator.address` |

To reply to an inbox item, the model sends to the item's source. A reply
in a thread goes to the thread, because the source holds it. A reply needs
no other tool and no lookup. The adapter decides what a thread is. A
family with no threads rejects an address with `/<thread>`.

### Allowed addresses

`send` reaches only allowed addresses. This limits where an injected
instruction can send data. An address is allowed if it is:

- `operator`;
- in `channels.send_to`;
- the source of an inbox item that was delivered to this agent, a
  thread of that source, or the conversation of that source (the source
  without its thread: a top-level post where the item was);
- in an agent, `subagent:<name>` of each subagent that it runs; in a
  subagent, `parent` (M7, `core/children.md`). `subagent` needs no
  entry in `channels.enabled`: agentd enables it while the agent runs a
  subagent. A subagent's `channels.enabled` is `["parent"]` (`core/children.md`,
  "Subset"), so it reaches no one else.

Any other address gives `Error`: `<address> is not an allowed address.
Allowed: <addresses>. To allow it, the operator adds it to
channels.send_to.`

### Adapter contract

```rust
trait Channel {
    fn family(&self) -> &'static str;
    fn start(&self, inbox: InboxHandle) -> Result<()>;   // inbound
    fn send(&self, to: &Address, msg: &Outgoing, key: &IdemKey) -> Result<SentId, SendError>;
    fn verify(&self, to: &Address, key: &IdemKey, started: Option<Timestamp>) -> VerifyResult;
        // key: core/step.md; started: the step's first step_started ts, if logged
    fn meta_schema(&self) -> JsonSchema;                 // inbox item meta for this family
    fn max_text(&self) -> usize;                         // largest text that send accepts
    fn files(&self) -> bool { false }                    // whether send can attach files
}

struct Outgoing {
    text: String,
    files: Vec<Attachment>,   // empty unless files() is true
}

struct Attachment {
    path: PathBuf,            // as the tool resolved it
    name: String,             // the last component of path
    len: u64,                 // bytes, when the router checked it
}
```

Every adapter must:

1. Give every inbound item a dedupe key, and send its receipt to the medium
   only after `inbox::receive` returns (R15).
2. Set `sender` on every inbound item from the medium, never from the
   message text (`core/inbox.md`, "Senders").
3. Make `send` safe to retry: either the medium dedupes by `key`, or
   `verify(key)` can tell whether a message with that key exists.
4. Put the inbound item's reply address in its source, so that a send to the
   source reaches the sender.
5. Hold no credential on the VM. The credential lives in exe.dev or fleetd
   (R1).
6. Pass the contract test suite (see "Tests").
7. If it carries messages between agents, let the operator see each one
   (P12). Slack: `send` posts only where the operator is a member.
   `web`: every conversation is in the operator's web UI, so the medium is
   the check (`fleetd/chat.md`, invariant 6).

### send tool

| field | value |
|---|---|
| input | `to` (address), `text`, `files` (optional: paths of files on the VM) |
| output | `sent to <resolved address> as <sent_id>` |
| policy | `Verify`, through the adapter's `verify` |
| background | no |

- `operator` resolves to `operator.address` at send time. The step input
  keeps `operator`, and the output shows the resolved address.
- Text over `max_text` gives `Error` with the limit. The adapter does not
  split a message.
- `files` attaches files, for example screenshots: at most 10, each a
  regular file of at most 20 MB (the adapter may hold it in memory). A
  relative path resolves against `tools.workdir`. Images (png, jpeg, gif,
  webp) are the case to serve; other types pass as the medium takes them.
  The router checks, with no adapter call and in this order: the
  adapter takes files (`Channel::files`), else `Error`: `files are not
  supported on <family>. Send the text without files.`; then each file:
  more than 10, missing or unreadable, not a regular file, or over 20 MB
  gives `Error` that names the file and the fix. `slack`
  (`agentd/channels/slack.md`, "Files") and `web`
  (`agentd/channels/web.md`, "Outbound") take files; `cli`, `dashboard` and
  the agent links reject them.
- An adapter that takes files keeps rule 3 for the whole send: one
  idempotency key covers the text and its files, and `verify` finds the
  send by its key.

### Model knowledge

The identity text (`core/context.md`) lists the enabled channel families,
the operator address and `channels.send_to`, as they were at the last
compaction. A change goes to the model as a `system` item
(`core/inbox.md`), and the identity text gets it at the next compaction.

## Functions

- `start_all()`: called by startup after `inbox::open()`, and again at
  each step boundary that loads a definition. Starts each enabled
  channel's inbound side that has not started, except `cli`
  (`agentd/startup.md`). A version that adds a family to
  `channels.enabled` thus gets its inbound with no restart. An adapter
  that cannot start at a boundary writes its error to stderr; the
  definition stays loaded.
- `resolve(address) -> Result<(Channel, Address)>`: maps `operator` to its
  address, checks "Allowed addresses", then finds the enabled channel for
  the family.
- `send(to, text, files, step_id)`: the `send` tool's effect. `resolve`, the
  `max_text` and `files` checks, then the
  adapter's `send` with the step's idempotency key (`core/step.md`).
- `verify(to, step_id)`: the `send` tool's verify check. `resolve`, then the
  adapter's `verify`.

## Invariants

1. Only adapters know a medium. No code outside an adapter branches on a
   channel family.
2. Every channel's inbound items have dedupe keys.
3. `send` with the same `step_id` delivers at most one message, across all
   reruns.
4. The model reaches every channel through the one `send` tool.
5. A send to an item's source reaches the sender of that item.
6. `send` never reaches an address that is not allowed.
7. Every inbound item from a channel has its `sender` from the medium.

## Failures

| Failure | Behavior |
|---|---|
| Address family unknown or not enabled | `Error`: `channel <family> is not enabled. Enabled: <families>`. No effect. |
| `operator.address` not set | `Error`: `no operator address. Send to one of: <addresses>`. The list is each enabled family with no detail, and the distinct sources of the last 10 channel items. No alert. |
| Adapter `send` fails | `Error` with the adapter's message. The model decides what to do. |
| Crash after the adapter sent, before `step_completed` | Recovery calls `verify`. `Happened` → `Ok, verified: true`. |
| Inbound side of a channel stops | The adapter restarts it with backoff. After `channels.down_alert` down, agentd raises `channel_down`. |

## Tests

Contract test suite. Each adapter runs it against a fake of its medium:

- Given the same inbound message twice, then the inbox has one item.
- Given a kill after `receive` and before the receipt, when agentd restarts
  and the medium resends, then the inbox has one item.
- Given a `send` that reruns with the same `step_id`, then the medium has
  one message.
- Given a kill after the medium accepts a message and before
  `step_completed`, then recovery gives `Ok, verified: true` and no second
  message.
- Given an inbound item, when the model sends to its source, then the
  sender gets the message.
- Given text over `max_text`, then the outcome is `Error`, and the medium
  gets nothing.
- Given an inbound message, then the item's `sender` is the medium's
  sender id, also if the text claims another sender.
- Given an item in a thread, when the model sends to its source, then the
  reply is in the thread.

A rerun channel — `dashboard`, whose `verify` always answers `NotHappened`
(`fleetd/dashboard.md`, "The dashboard channel") — runs the same suite with
the two rerun checks read as: given a `send` that reruns with the same
`step_id`, or a kill after the medium accepts a message, then `verify` never
says `Happened` and each rerun sends cleanly. Every other check is unchanged.

Shared tests:

- Given `operator.address = "cli"`, when the model sends to `operator`, then
  the CLI gets the message, and the output shows `cli`.
- Given `operator.address = "chat:dm/pm"`, when the model sends to
  `operator`, then `pm`'s DM with the operator has the message, and its
  output shows `chat:dm/pm`.
- Given no `operator.address`, when the model sends to `operator`, then the
  outcome is `Error`, and the text lists the valid addresses.
- Given a send to a family that is not enabled, then the outcome is `Error`,
  and no adapter runs.
- Given a delivered item from `slack:C1/5.5`, then a send to `slack:C1` is
  allowed.
- Given a send to `slack:#other` that is not in `channels.send_to` and was
  never a source, then the outcome is `Error`, the text lists the allowed
  addresses, and no adapter runs.
- Given a channel enabled in the definition, then the tools array does not
  change, and the model gets a `system` item.
- Given a send with `files` to `cli`, then the outcome is `Error`: `files
  are not supported on cli`, and no adapter runs.
- Given a send with a missing file, a directory, a file over 20 MB, or 11
  files to an adapter that takes files, then the outcome is `Error` that
  names the file or the limit, and the adapter does not run.

## Config

| field | default | meaning |
|---|---|---|
| `channels.enabled` | `["cli"]` | enabled channel families |
| `channels.<family>.*` | per adapter | adapter settings, in the adapter's spec |
| `channels.down_alert` | `5m` | inbound downtime before an alert |
| `operator.address` | none | where `operator` resolves |
| `channels.send_to` | `[]` | addresses that `send` may reach in addition to `operator` and delivered sources |

## Not in scope

- Edits and reactions. Later, per adapter. Files on adapters other than
  `slack` and `web`.
- The `agent` adapter: not built. Agents talk in `web` rooms and DMs
  (`fleetd/chat.md`), which the operator reads (P12), so
  `fleetd/messaging.md` is superseded.
- Which agent may message which agent, and delivery receipts between
  agents: `fleetd/chat.md`, "Route", and `channels.send_to`.
- Each medium's details: the adapter specs in the table.
- Removing Slack: Release 2 of `pl-112b69` (O13), which deletes the `slack`
  row and its adapter with the rest of Slack.
