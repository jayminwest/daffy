# agentd/channels/cli

## Purpose

The `cli` channel and the local control socket. The operator uses the
`daffy` command on the agent's machine to talk to the agent, pause it,
resume it and follow its log. It is the first channel (M0), and it stays
after M3 for use over ssh.

## Data

### Socket

agentd listens on `<data>/agentd.sock`, a Unix socket with mode `0660`.
Its group is agentd's process group: `daffy-op` on a VM (`agentd/vm.md`),
so the operator's login can connect. agentd also checks the peer's uid
(`SO_PEERCRED`, or `getpeereid` on macOS) on each connection. The
operator's uid gets every op: `agentd --operator <user>`, else agentd's
own uid. When the operator is another user, agentd's own uid gets the
link ops only (`link_send`, `link_verify`, `link_hold`): the other agentd
of the parent link (`core/children.md`, "Parent link"). Any other op from
it answers code `not_allowed` (exit 1), and the connection stays open.
Any other peer gets one `not_operator` line (exit 1), hint `run daffy as
<operator>, without sudo`, and is closed before agentd reads a byte of its
own, so it cannot change the log. agentd answers before it reads, so
`daffy` reads that line even when its own write fails first: a user that
is not the operator sees `not_operator`, not `agentd_down`. From M3, tools
run as another uid (O14), so the agent cannot pause, resume or speak as
the operator. In M0-M2 both uids are the operator's, and that risk is
accepted. The socket holds no credential (`core/channels.md`).

The protocol is newline-delimited JSON. Each request has an `op`. Each
response is one JSON line, except `follow`, which streams.

| op | request | response | effect |
|---|---|---|---|
| `send` | `{id, text}` | `{seq}` | `inbox::receive` of a `cli` item |
| `pause` | `{reason}` | `{seq}` | appends `agent_paused{by: Operator}` |
| `resume` | `{}` | `{seq}` | appends `agent_resumed{by: Operator}` |
| `status` | `{}` | see "Status" | none |
| `follow` | `{since, kinds?, wait?}` | a stream of events as JSON lines | none |
| `compact` | `{emergency, reason}` | `{seq}` | `emergency: false`: asks for an `Operator` compaction at the next boundary. `true`: `compaction::run_direct(Emergency)` (`core/compaction.md`) |
| `purge` | `{match, reason}` | `{seq, events}` | `log::purge` (M3). `events`: how many events it rewrote |

An error response is `{"error", "code", "hint"}`, with `code` from the
CLI contract (`cli.md`). The text follows the errors rule in `README.md`.

- `follow` with `wait: false` ends (closes the connection) after the last
  committed event; `daffy log` without `--follow` uses it. Such a stream is
  never dropped. The default `wait: true` streams new commits. A drop can
  cut the last line, so a client keeps only lines that end in a newline.
- `purge` needs both fields. No answer holds `match`. It answers code
  `not_found` (exit 3) when no event holds `match`, `conflict` (exit 4)
  when only events at or after the head do (the hint says to run `daffy
  compact` first), and `invalid` (exit 5) for an empty `match` or
  `reason`, or a `match` that is also a fixed value of the log's schema
  (the hint says to give the whole secret).
- `compact` with `emergency: false` sets an in-memory flag that the loop
  reads at the next boundary (`should_compact`, `Operator`). The answer is
  the last committed seq; a restart drops the request. Before the
  definition is loaded, `compact` answers code `unavailable` (exit 1),
  after the pause check of `emergency: true`.

### Inbound

- `id` is a UUID that the `daffy` client makes for each message. It is the
  dedupe key. The client sends the same `id` on a retry.
- The source is `cli`. There is one `cli` address, with no threads. Every
  connected client sees every reply.
- `sender` is `operator`. `allow_from` does not apply: the uid check is
  the sender check.
- agentd sends `{seq}` only after `receive` commits (R15). A client that
  gets no response in 5 s, or loses the connection, sends again with the
  same `id`, up to 3 times. Then it exits with 8.
- `meta` is `{}`.
- The socket accepts items from startup step 8 on, before recovery
  (`agentd/startup.md`).

### Outbound

The log is the medium. A `send` to `cli` puts the message in the step's
input. The message exists when the step's `step_completed` commits with
`Ok`. A client sees it through `follow`.

- `send` writes nothing outside the log. It returns `sent_id = step_id`.
- `verify(key)` returns `Happened`. Recovery calls `verify` only for a step
  whose `step_started` is in the log, and that event already holds the
  message. A step has one `step_completed`, so a client sees one reply.
- No client needs to be connected. A client that connects later reads the
  message from the log.
- `max_text` is `channels.cli.max_text`.

### Status

```json
{
  "agent": "pm",
  "paused": null,
  "activity": "idle",
  "step": null,
  "compaction": null,
  "pending_items": 0,
  "next_timer": "2026-10-26 02:00 -07:00 (in 11h 57m)",
  "head": 1830,
  "last": 1874,
  "context_tokens": 41200,
  "definition": "sha256:3f9c...",
  "binary": "0.1.0 (a1b2c3d)",
  "timezone": "America/Los_Angeles"
}
```

- `paused`: `null`, or `{by, reason, since}`.
- `activity`: `idle`, `step`, `compacting` or `paused`. When more than one
  is true, the first of `paused`, `compacting`, `step` wins. `paused` wins
  over all: a paused agent needs the operator. The other fields still show
  the open compaction and the step in flight.
- `step`: the step in flight, `{step_id, kind, tool, started}`, or null.
- `compaction`: the seq of the open `compaction_started`, or null.
- `last`: the seq of the last event. `daffy chat` follows from it.
- `timezone`: the definition's `timezone`. Clients show times in it.
- `context_tokens`: the input tokens of the last model response.

### daffy command

`daffy` follows the CLI contract (`cli.md`): global flags, the JSON
envelope, streams and exit codes. It is a thin front end: each command is
one socket request.

| command | does | `--json` data |
|---|---|---|
| `daffy send <text>` | sends one message | `{seq}` |
| `daffy chat` | reads lines from stdin and sends each one. Prints each `cli` reply and each item it sent, in `seq` order. | a stream |
| `daffy pause [reason]` | pauses the agent | `{seq}` |
| `daffy resume` | resumes the agent | `{seq}` |
| `daffy status` | prints the status | the status fields |
| `daffy log [--since <seq>] [--follow] [--kinds <k,...>] [--groups <g,...>]` | prints events | events; a stream with `--follow` |
| `daffy compact [--emergency] [reason]` | asks for a compaction | `{seq}` |
| `daffy purge --reason <text>` | purges the text on stdin (one line, not echoed at a terminal) before the head (M3) | `{seq, events}` |

- Every command takes `--data <dir>`, default `/var/lib/daffy` when that
  directory exists (an agent VM), else `~/.daffy` (`agentd/vm.md`).
- `daffy chat` follows from `--since`, or from the last event. At the end
  of stdin it prints up to the event that was last then, and exits.
- `daffy chat` output, one line per entry, times in the definition's
  `timezone`:
  - an item that it sent: `<HH:MM> you: <text>`;
  - a reply to `cli`: `<HH:MM> <agent>: <text>`;
  - with `--steps`, each step: `<HH:MM> · <tool or model> <outcome>
    <duration>`.
- `daffy log` prints one line per event, the log line of
  `fleetd/dashboard.md` ("Log lines"): `<HH:MM:SS> <seq> <kind> <detail>`
  in aligned columns, times in the definition's `timezone`, no header.
  A date line `-- <YYYY-MM-DD> <weekday> --` goes before the first event
  and before the first event of each new day in that zone. A model step's
  `step_completed` line ends with `, upstream <name>` when the response
  names the upstream that served it (daffy-3792a0).
- `follow` and `daffy log --json` lines are `{seq, ts, kind, v, source,
  step_id, payload}`, with the wire encoding of `core/log.md`.
- `daffy log --groups` keeps the kinds of the groups the dashboard's log
  filter bar offers (`core/log.md`, "each kind names its group":
  `KindGroup`), several names comma-separated or repeated, `--group` the
  same flag. Given `--kinds` too, the request's `kinds` are the union, each
  once. An unknown group exits 5 and its hint lists the valid names.
- `daffy compact --emergency` needs a paused agent. Else it exits with 4
  and a hint to run `daffy pause` first.
- Error codes map from the socket's `code` field. `already paused` and `not
  paused` are `conflict` (4). agentd not running is `agentd_down` (8). Its
  hint names the socket path and the command that starts agentd. A peer
  that is not the operator is `not_operator` (1), its hint saying to run
  daffy as the operator, without sudo.

## Functions

- `start(inbox)`: the `Channel` start. Listens on the socket. Removes a
  socket file that no process listens on.
- `send(to, msg, key)`: returns the step id as `sent_id`.
- `verify(key)`: returns `Happened` with the same output.
- `follow(since, kinds)`: reads events with `seq > since` from a read-only
  connection. Then it waits for new commits and streams them.

## Invariants

1. A `cli` item gets its `{seq}` response only after its `inbox_received`
   commits.
2. One `id` gives one `inbox_received`, across every retry.
3. A `cli` reply exists if and only if its `send` step has `step_completed`
   with `Ok`.
4. `follow` never reads through the writer task. It cannot delay a step.
5. Only the operator's uid and agentd's own get an op answered on the
   socket, and agentd's own uid, when it is not the operator's, gets the
   link ops only. Any other peer gets one `not_operator` line, then the
   close.

## Failures

| Failure | Behavior |
|---|---|
| agentd is not running | The client exits with code 8 (`agentd_down`) and prints how to start agentd. |
| The peer is not the operator | `not_operator` (exit 1): `uid <n> is not the operator; agentd answers only <operator>`, hint `run daffy as <operator>, without sudo`. |
| Client disconnects before `{seq}` | The client sends again with the same `id`. Dedupe gives the first seq. |
| Stale socket file after a crash | `start` removes it and listens again. |
| `follow` client is slow | agentd drops the client after `channels.cli.follow_buffer` events. The client reconnects with `since` = its last seq. Nothing is lost. |
| `pause` on a paused agent | `Error`: `already paused by <by> since <time>: <reason>`. |
| `resume` on an agent that is not paused | `Error`: `not paused`. |

## Tests

- The contract test suite (`core/channels.md`). The fake medium is a
  `daffy` client on the socket.
- Given `daffy send hello` twice with one `id`, then the log has one
  `inbox_received`.
- Given a reply to `cli` while no client is connected, when `daffy chat`
  connects with `--since` before the reply, then it prints the reply.
- Given `daffy pause "testing"`, then the log has `agent_paused{by:
  Operator}`, and `status` shows `paused`.
- Given a paused agent with an open compaction, when `daffy status` runs,
  then `activity` is `paused`, and `compaction` is the seq of the
  `compaction_started`.
- Given a kill of agentd, when `daffy status` runs, then it exits with code
  8.
- Given a connection from a uid that is neither the operator's nor
  agentd's, then agentd answers one `not_operator` line and closes it, and
  the log does not change.
- Given a connection from agentd's own uid while the operator is another
  user, when it sends `send`, `pause` or `status`, then each answers
  `not_allowed`, the log does not change, and `link_verify` answers.
- Given a kill after a `send` to `cli` started, when agentd restarts, then
  the step is `Ok, verified: true`, and `follow` shows one reply.
- Given `daffy compact --emergency` on an agent that is not paused, then
  it exits with code 4.
- Given `daffy pause` on a paused agent with `--json`, then stdout has one
  envelope with `code: "conflict"`, and the exit code is 4.
- The CLI contract tests (`cli.md`).
- Given a socket file from a crashed agentd, when agentd starts, then it
  listens on the socket.
- Given a `follow` client that reads nothing, then steps do not wait for
  it.

## Config

| field | default | meaning |
|---|---|---|
| `channels.cli.max_text` | `100KB` | largest `send` to `cli` |
| `channels.cli.follow_buffer` | 10000 | events buffered per `follow` client before a drop |

## Not in scope

- Remote access. The operator uses ssh to the VM (M3) or the dashboard
  (M4).
- More than one `cli` address. All clients share one address.
- Editing the definition. The operator edits `<data>/definition.toml`
  (`agentd/startup.md`).
