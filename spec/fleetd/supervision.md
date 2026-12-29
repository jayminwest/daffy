# fleetd/supervision

## Purpose

The fleetd process: its data, its own log, its view of each agent, the
alerts it sends to the operator, and the commands it sends to agents.
fleetd is a single point of failure for model calls, so a fleetd crash
must cost nothing but time.

## Data

### Process and files

`fleetd.service` on the fleet VM (`agentd/vm.md`, role `fleet`): `User=fleetd`,
`Restart=always`, `RestartSec=2s`. Two HTTP ports. 8000, private: the
agent API (`/v1/…`) and the dashboard (M4). 8001, public: Slack's events
and the Slack install redirect only (`fleetd/slack.md`).

| path | owner, mode | holds |
|---|---|---|
| `/var/lib/fleetd` | `fleetd:daffy-op`, `0710` | data directory |
| `/var/lib/fleetd/fleet.db` | `fleetd`, `0600` | the tables below, and those of `fleetd/definitions.md` and `fleetd/model-proxy.md` |
| `/var/lib/fleetd/replicas/<agent>.db` | `fleetd`, `0600` | replicas (`agentd/replication.md`) |
| `/var/lib/fleetd/fleetd.sock` | `fleetd:daffy-op`, `0660` | control socket for `daffy` on the fleet VM. Peer uid check: `exedev` only, as in `agentd/channels/cli.md`. Any other peer (root through `sudo`, `fleetd`) gets one `not_operator` line, hint `run daffy as exedev, without sudo`, and is closed unread; a user the mode keeps out gets the same code from `daffy`. |
| `/var/lib/fleetd/fleetd.lock` | `fleetd` | `flock`, one fleetd per directory |
| `/var/lib/fleetd/operators` | the operator (`root`), `0644` | the exe.dev user ids that may use the dashboard, one per line (`fleetd/auth.md`). fleetd reads it at start. |

SQLite pragmas as in `agentd/startup.md`.

### fleetd's log

```sql
CREATE TABLE fleet_events (
  seq      INTEGER PRIMARY KEY AUTOINCREMENT,
  ts       INTEGER NOT NULL,
  kind     TEXT NOT NULL,
  v        INTEGER NOT NULL,
  actor    TEXT NOT NULL,       -- `operator`, `fleetd`, `agent:<name>`, `dashboard:<email>` (fleetd/auth.md)
  agent    TEXT,                -- the agent it is about, if any
  payload  TEXT NOT NULL        -- JSON, wire encoding of core/log.md
);
```

Append-only, like the agent log. Every operator action and every fleetd
decision that changes what an agent may do is here.

| kind | payload |
|---|---|
| `fleetd_started` | binary version, down time |
| `kill_switch_set` / `kill_switch_cleared` | reason |
| `fleet_budget_set` | old, new (USD or none) |
| `agent_held` / `agent_released` | reason |
| `command_queued` / `command_applied` | id, op, agent seq of the effect |
| `alert` | code, text, agent seq if from a replica |
| `restore_started` / `replica_rebuilt` | agent, epoch, replicated_seq |
| `definition_saved` | agent, version (the row is in `definition_versions`) |
| `agent_stopped` / `agent_started` | reason (`fleetd/dashboard.md`, "Kill and start") |
| `alert_acked` | alert_seq, note (`fleetd/dashboard.md`, "Alerts") |
| `login_refused` | user, code, path (`fleetd/auth.md`) |

### State tables

```sql
CREATE TABLE fleet_state (           -- one row
  kill_switch  INTEGER NOT NULL,     -- 0 or 1
  fleet_budget INTEGER               -- USD micros; NULL = none
);

CREATE TABLE holds (                 -- agents the operator stopped
  agent  TEXT PRIMARY KEY,
  since  INTEGER NOT NULL,
  reason TEXT NOT NULL
);

CREATE TABLE commands (
  id       INTEGER PRIMARY KEY,
  agent    TEXT NOT NULL,            -- the agent, or a subagent's path `<agent>/<name>` (operator commands, budget `resume`)
  op       TEXT NOT NULL,            -- `pause`, `resume` or `compact`
  by       TEXT NOT NULL DEFAULT 'fleetd', -- `fleetd` or `operator` (fleetd/dashboard.md)
  reason   TEXT NOT NULL,
  queued   INTEGER NOT NULL,
  applied  INTEGER                   -- ms, NULL until agentd acks
);
```

### Commands to agentd

fleetd cannot open a connection to an agent. agentd holds one open:

```
GET  /v1/control?after=<id>&wait=<seconds>   → 200 [{id, agent, op, by, reason}] | 204
POST /v1/control/ack {id, seq}               → 200
```

- Whose commands they are is the request's `x-daffy-agent`
  (`core/children.md`, "Attribution"): none or the VM's agent, the
  agent's; a subagent's path, that subagent's. A subagent's agentd sends
  its path on both requests, as its definition sync does. A subsession's
  path gets 404 `not_found` (it takes no command), any other path 403
  `wrong_agent`. Only the VM's agent's own requests count as its last
  contact ("Agent status"), not a subagent's.
- Each command carries the `agent` it is for. A subagent's agentd applies
  and acks only commands whose `agent` is its path. Any other answer (a
  fleetd older than this field, which ignores the header and sends the
  agent's commands) is an error of the poll: one stderr line, a retry
  after `definition.retry`, and no ack, so a child never takes its
  parent's commands.

- 204: no command within `wait`, or fleetd's stop started ("Stop").
- A task in agentd, like the definition sync task
  (`fleetd/definitions.md`), long-polls with `wait` =
  `definition.sync_wait`.
- `pause` appends `agent_paused{by: Fleetd, reason}` unless the agent is
  paused. `resume` appends `agent_resumed{by: Fleetd}` only if the last
  pause was by `Fleetd`. A pause by the operator or by agentd is the
  operator's to clear (`agentd/loop.md`).
- A command `by` `operator` is applied as `daffy pause`, `daffy resume`
  and `daffy compact` (`fleetd/dashboard.md`, "Commands to agentd"). A
  `by` that agentd does not know changes nothing; a fleetd that sends no
  `by` means `fleetd`.
- Each op sets a state, so applying one twice is safe. A crash before the
  ack applies it again.
- agentd acks with the seq of the event it appended, or the current seq
  if no event was needed.

fleetd queues commands for:

| cause | op |
|---|---|
| kill switch set | `pause` to every agent |
| kill switch cleared | `resume` to every agent |
| `daffy fleet hold` | `pause` to that agent |
| `daffy fleet release` | `resume` to that agent |
| budget room with `limits.budget_resume = "auto"` | `resume` to the path that waits: the agent or a subagent (`fleetd/model-proxy.md`, "Budget waits") |
| the dashboard | `pause`, `resume`, `compact` by `operator` (`fleetd/dashboard.md`, "Commands to agentd") |

The kill switch and a hold also refuse model calls (`fleetd/model-proxy.md`,
checks 2 and 3), so a model call in flight at that moment fails, and no new
one starts. A tool step that runs completes, and no new step starts after
the pause.

Children (M7, A13): fleetd's own commands (each cause above but the
dashboard and a budget `resume`) go to the VM's agent only; a budget
`resume` goes to the path that waits, the agent or a subagent
(daffy-8771). The
agent's agentd passes a `pause` and a `resume` on to its children
(`core/children.md`, "Cascade"): it freezes and thaws its subsession
units and pauses and resumes its subagents by `Parent`. A hold of the
agent also refuses every call of its descendants (model proxy check 3,
gateway check 5), so no child's model call succeeds while the agent is
held, even before the `pause` reaches it.

An operator's command (`daffy fleet pause|resume|compact`, "Commands
(CLI on the fleet VM)") can name a subagent by its path `<agent>/<name>`
(daffy-acac; A14: the operator reaches a child through fleetd's
functions, not through channels of the child's own). fleetd queues it for
that path, and the subagent's agentd applies it as the agent's would: a
`pause` by `operator` is `agent_paused{by: Operator}`, which a resume of
the parent does not clear (`core/children.md`, "Cascade"). Before it
queues, fleetd checks the path in the parent's replica:

- a subagent with a `subagent_started` and no later `subagent_ended`:
  queued;
- one that ended, or that the replica never started: `not_found`,
  "`<path>` ended" or "`<agent>` has no subagent `<name>`", hint `see
  'daffy fleet children <agent>'`; nothing is queued;
- a subsession's path: `invalid`, "`<path>` is a subsession: it takes no
  command, only its task" (`core/children.md`, "Not in scope").

The resume check is the agent's: the kill switch, a stop or a hold of the
VM's agent refuses it. A compact reads the pause in the subagent's own
replica. A command queued just before its subagent ended stays unacked in
`commands`: nothing polls for it any more.

### exe.dev access

fleetd needs the VM state and, for a silent agent, the unit state. It uses
the exe.dev HTTPS API through an http-proxy integration `daffy-exe-api`, attached
to `tag:daffy-fleet`. The integration holds an exe.dev API token with
`cmds = ["ls", "ssh", "integrations add"]`. The token never reaches the fleet VM.
The `ssh` scope reaches every VM of the account, not only agents. That
is accepted for the MVP (P9). `integrations add` is for Slack (P11). exe.dev
scopes `cmds` by full command name: `integrations` alone grants nothing.

- `ls --json`: VM name, status, tags. Every `supervision.vm_poll`. The
  answer is `{"vms": [{"vm_name", "status", "tags", ...}]}` (checked live:
  `vm-live` exe-api-ls).
- `ssh <agent> /run/current-system/sw/bin/systemctl show agentd -p ActiveState,SubState,Result,NRestarts,ExecMainStatus`
  and `ssh <agent> /run/current-system/sw/bin/journalctl -u agentd -n 20 -o cat`:
  only for an agent that is silent (checked live 2026-10-27: `vm-live` exe-api-probe).
- From M4: `ssh <agent> /run/wrappers/bin/sudo -n /run/current-system/sw/bin/daffy-deploy <sha12>` (`agentd/vm.md`).
- `integrations add slack --attach vm:<agent>`: a new agent's Slack
  bot (`fleetd/slack.md`).

exe.dev's exec shell (`/exe.dev/bin/sh`) has no NixOS `PATH`: a bare
`systemctl` exits 127. Each command on a VM thus names its binary by
absolute path. fleetd sends `Accept: application/x-ndjson` and reads the
exit code from the last line. A command that ran and exited non-zero is
not an outage of `daffy-exe-api` (no `exe_api_down`); the probe then
learns no unit state. Every call counts, not only the watch's: a kill or
a start (`stops`) and the dashboard's files page note each answer the
same way, so an outage raises `exe_api_down` once, whichever call saw it
first (`note_exe_api`).

### Agent status

fleetd derives one status per agent, in this order (the first that holds):

| status | when |
|---|---|
| `vm_<state>` | the VM is not `running` (from `ls`) |
| `stopped` | in `stops`: the operator killed the agent (`fleetd/dashboard.md`, "Kill and start") |
| `failed` | the unit is `failed`: an exit code from `agentd/startup.md`, or the start limit |
| `crash_loop` | `NRestarts` grew by 3 or more in `supervision.silent_after` |
| `silent` | `now - last_contact > supervision.silent_after`, unit state not known yet |
| `rejected` | the agent's last request got 409 other than `behind`; a `diverged` to a resend (`after.seq` below `replicated_seq`) counts only if no push is accepted within 2 s, as agentd may go on from fleetd's row (`agentd/replication.md`, "Push" step 4) |
| `held` | in `holds` |
| `paused` | the replica's projection says paused |
| `waiting` | a step is in flight in the replica, and the agent's last `model_calls` row is an upstream failure of class upstream down (`core/provider.md`, "Errors"): a status of 429, 500, 502-504 or 529 with `x-daffy-upstream`, or an `upstream_error`, and no answer from another upstream than the pin. A row with no `pinned` names no upstream, so it is no wait. The wait carries the pinned upstream, the outage's `since` (`provider_down`, or the call's start with no row) and the agent's tries since then (`provider_down::waiting`) |
| `working` | a step is in flight in the replica |
| `idle` | else |

Each agent's view also has: `replicated_seq`, `agent_seq`, lag, the running
and the latest definition version, the last `agentd_started`, cost and
tokens in the last 24 h, cache hit rate, open alerts, and `upstream`: the
upstream that served its most recent `model_calls` row of the last 24 h
that reported one, left out of the JSON when none did (daffy-3792a0).

### Child status (M7)

A child has no row in the Fleet page's agents table: it shows under its parent
(`fleetd/dashboard.md`, "Children"). fleetd derives its status from the
parent's replica, and from the child's own replica:

| kind | status | when |
|---|---|---|
| subsession | `running` | a `subsession_started` with no `subsession:<step_id>` item |
| subsession | `done`, `failed`, `ended`, `lost` | the item's `meta.status` (`core/children.md`, "Result item") |
| subagent | `paused`, `working`, `idle` | a `subagent_started` with no `subagent_ended`; the status from the subagent's replica, as for an agent |
| subagent | `ended` | a `subagent_ended` |

The cost of a child is the sum of its `model_calls` rows; an agent's cost
includes its children's (`fleetd/model-proxy.md`, "Budgets"). Its row also
names `upstream`: the upstream that served its most recent call that
reported one, left out when none did (daffy-3792a0).

### Alerts to the operator

Sources:

- every `alert_raised` event in a replica (`core/log.md`, "Alerts");
- fleetd's `provider_down` (agent `fleet`), one per outage of an
  upstream: an outage of upstream `u` starts at a `model_calls` row
  pinned to `u` that is an upstream down failure, after one that
  answered, and ends at the next row pinned to `u` that answered. fleetd
  raises it when the outage is `supervision.provider_down_after` old
  (default `2m`), with the text `upstream <u> has failed since <time>
  for <n> agents (<names>). Last error: <status> <upstream_error>. The
  agents wait and go on by themselves.` At the end of the outage fleetd
  acks it with by `fleetd` and the note `answered again at <time> after
  <duration>`, and pushes that line once. While a `provider_down` for
  `u` is open, an agent's `upstream_down` for `u` is recorded but not
  pushed (delivery `quiet`), so an outage is one push, not one per agent;
- a procedure run's operator push, a `proc_push` row
  (`fleetd/procedures.md`, "Notify"): pushed with its own title, quiet
  per procedure and status; its `proc_failed` alert is never pushed;
- fleetd's own: `replication_lag`, `agent_down` (status `failed`,
  `crash_loop` or `silent`, once fleetd has heard from the agent: a
  replica push, or any request since fleetd's start. An agent that is
  added but not yet provisioned shows `silent` and raises nothing), `budget`, `fleet_budget`, `replica_corrupt`,
  `disk_low` on the fleet VM, `exe_api_down` and `fleet_silent` (no
  agent: "Failures").

A `budget` or `fleet_budget` alert is about the caller's path, the agent
or a child (`pm/verifier`): its row's `agent` and its push title
(`daffy pm/verifier: budget`) name the child, and `alert_quiet` counts
per path (daffy-8771). The exception is a `budget` refusal by an
ancestor's cap (daffy-aaf7d5): its row is about that ancestor, since the
cap is the ancestor's and its text already names the caller (`agent pm,
an ancestor of pm/lead, spent ...`). fleetd scans only the VM agent's
replica for `alert_raised`, not yet a child's.

So one cap is one alert (daffy-aaf7d5). An alert about a descendant path
folds into an ancestor's alert of the same `budget` or `fleet_budget`
code while the ancestor's is open (no ack) or was pushed within
`alert_quiet`: its row is recorded and its delivery is `quiet`, not a
second push. An agent that hits its cap, and every child it refuses,
raises one alert, not one per path. A child's own smaller
`limits.daily_cost`, with no ancestor alert open, is its own alert and
is pushed as before; so is any other code of a descendant, and a path
that is no ancestor (`pm-2` is no parent of `pm`).

Each alert is a `fleet_events` row `alert` and a push through the exe.dev
`notify` integration (`POST https://notify.int.exe.xyz/`, `Content-Type:
application/json`, body `{"title": "daffy <agent or fleet>: <code>",
"body": "<text>"}`; the integration answers 400 "invalid JSON" to any
other body, checked live: `vm-live` notify). From M4 the
dashboard shows them. One alert per replica event: fleetd records the
agent seq, so a restart of fleetd does not send it again. Within
`supervision.alert_quiet`, the same agent (or the fleet) and code is
pushed once:

- An agent's alert (an `alert_raised` in its replica) is an event of the
  agent's log, so each one is recorded: a repeat within `alert_quiet`
  gets its row but no push.
- fleetd's own alert comes from a look that sees the same condition again
  (each `vm_poll`, each disk check) or from a request that anyone can
  send (`slack_bad_signature`). A repeat within `alert_quiet` writes no
  row: one row per condition per `alert_quiet`, so no look and no outside
  caller makes `fleet.db` grow without bound.

An `agent_down` alert holds the exit code, its name from
`agentd/startup.md`, the last journal lines, and the operator action from
that table.

A push's body is the row's text, cut to 1800 bytes when it is longer:
notify refuses a longer body, and a cut ends with `… (alert <seq> <agent>
<code> cut: daffy fleet alerts)`, so the seq, agent and code survive it
and the whole text stays in the row (daffy-b1f115).

One integration outage is one push (daffy-3666cd). While a fleet outage
alert is open (`exe_api_down`, or `fleet_silent` while every watched agent
is down at once), an agent's `agent_down`, `replication_lag` and
`channel_down` are recorded but not pushed: their delivery is `quiet`, and
`agent_down`'s `ssh … systemctl status agentd` is the wrong step then,
since no agent's own agentd is at fault. Every other alert still pushes: a
`budget`, a `disk_low` or a `replica_corrupt` is not the outage. An agent
that goes down while the fleet alert is open gets no `agent_down` row of
its own; when the operator acks the fleet alert and the agent is still
down, the watch raises its `agent_down` then. A new episode after the ack
raises and pushes as usual. A `replication_lag` or `channel_down` recorded
while the alert was open stays open in `daffy fleet alerts` and on the
dashboard, folded under the fleet alert.

The pusher walks the rows in seq order and pushes each once. A row the
operator acked (`alert_acks`) before the pusher got to it is never
pushed: its delivery is `acked` and the cursor moves past it. A row older
than 15 min when the pusher looks is late, and more than one row due at
one look is a backlog: either goes out as one summary push, title
`daffy fleet: backlog`, body `<n> alerts while fleetd was not pushing
(oldest <age> ago): <agent> <code> x<count>, ... Read them with daffy
fleet alerts.` (at most 12 agent-and-code groups, then `and <n> more`;
at most 200 rows a summary), and each row's delivery is `late`. The rows'
own texts stay in `daffy fleet alerts`. So a fleetd that was not pushing
does not burst on the operator's phone (daffy-fd3dbb).

fleetd checks the free space of the filesystem of its data directory
once a minute, as `check_disk` in `core/log.md`. Under
`daffy.fleet.diskAlert` free (default 10%, as `limits.disk_alert`) it
raises `disk_low` on the fleet at most once an hour, counted from the
last `alert` row, so a restart does not raise it again early.

`daffy fleet alerts` and the dashboard's Alerts page read the rows
through one core read (`fleet::supervision::listing`, daffy-e0d2d1): the
`alert` rows and the `proc_push` rows, each with its delivery state
(`alert_deliveries`: pending, failed, rejected, pushed, quiet, acked,
late; `quiet` is coalesced by `alert_quiet` or folded under a fleet outage
alert). A push row shows as `proc:<name>` with its run's status as the
code and its body as the text; it has no ack, so it is never open and
`--open` does not list it.

`daffy fleet status` also prints the pusher's lag on its first line:
`alert lag <n>`, the `alert` and `proc_push` rows past `alert_cursor`
(`alert_cursor: {seq, lag}` in `--json`; daffy-21a89e). A lag that stays
up is a pusher that cannot push or record.

The texts of fleetd's own alerts on the fleet (no agent):

| code | text |
|---|---|
| `disk_low` | `<data> has <n>% free. The limit is <diskAlert>.` |
| `exe_api_down` | `fleetd cannot reach daffy-exe-api: VM and unit states are unknown, so a silent agent stays silent. Check the integration on the fleet VM (exe.dev integrations).` |
| `fleet_silent` | `every agent stopped reaching fleetd at once (<names>): the fleetd integration is down, or the fleet VM's network. The agents' own agentd may be fine. Check the integration on the fleet VM (exe.dev integrations).` (daffy-3666cd) |
| `tool_backend_down` | `backend <name> failed its refresh: <error>. Its catalog stays as it was. ` then, by the backend's `auth`: for `integration`, `Check its integration on the fleet VM (exe.dev integrations), then run daffy tools refresh <name>.`; for `github-app`, `Check its GitHub App auth on the fleet VM: the App key and installation (daffy.fleet.githubApp.appId, daffy github status), then run daffy tools refresh <name>.` (`fleetd/gateway.md`, "Refresh") |
| `provider_down` | `upstream <upstream> has failed since <time> for <n> agents (<names>). Last error: <status> <upstream_error>. The agents wait and go on by themselves.` One per upstream outage, `supervision.provider_down_after` after its first failed call; the first call that answers acks it with the recovery (`fleetd/model-proxy.md`, "Provider down") |

### Start

1. Lock. Held → exit 4.
2. Open `fleet.db`, `check_integrity`, migrate. Fail → exit 7.
3. Close `model_calls` rows with no `duration_ms` (`fleetd/model-proxy.md`).
4. Append `fleetd_started`.
5. Open the control socket and the HTTP ports.
6. Start the supervision loop: VM poll, silent checks, budget room,
   alert scan.

A fleetd restart loses no state that an agent needs: agents retry each
call (O10), and the replicas resume from `replicated_seq`.

### Stop

On SIGTERM or SIGINT fleetd drains its HTTP ports, then stops:

1. Both ports take no new connection and close their idle ones.
2. A long-poll (`/v1/control`, `/v1/definition`, `/v1/inbound`) answers
   204 at once, as at its `wait`, and a dashboard live stream ends (the
   browser's `EventSource` reconnects), so neither holds the drain. Each
   other request in flight may finish within the drain (`5s`): a replica
   push, a gateway call, a short model call. A connection still open
   then is cut: a long model stream (the agent retries it, O10).
3. The control socket closes and every task ends. Exit 0.

### Commands (CLI on the fleet VM)

| command | does |
|---|---|
| `daffy fleet status [<agent> \| <agent>/<child>]` | the status table, one agent's view, or one child's ("Child status"): its row of `daffy fleet children` and its 24 h usage |
| `daffy fleet kill --reason <text>` / `daffy fleet unkill` | the kill switch |
| `daffy fleet budget <usd>` / `--off` | the fleet budget |
| `daffy fleet hold <agent> --reason <text>` / `daffy fleet release <agent>` | stop or free one agent |
| `daffy fleet pause\|resume\|compact <agent> \| <agent>/<name> [--reason <text>]` | the operator's command to an agent or a subagent ("Commands to agentd"), as the dashboard's Pause, Resume and Compact (op `fleet_command {agent, command, reason}`). It prints the command's id; agentd applies it at its next poll. |
| `daffy fleet stop <agent> --reason <text>` / `daffy fleet start <agent>` | kill and start one agent (`fleetd/dashboard.md`, "Kill and start") |
| `daffy fleet alerts [--since <time> \| --open]` | the alert rows, or the open ones |
| `daffy fleet ack <seq>... [--note <text>]` | acknowledge alerts (`fleetd/dashboard.md`, "Alerts") |
| `daffy fleet log [--agent <name>]` | `fleet_events`, as the Fleet events lines of `fleetd/dashboard.md` ("Log lines") |
| `daffy restore <agent>` / `daffy replica rebuild <agent>` | `agentd/replication.md` |
| `daffy def …` | `fleetd/definitions.md` |
| `daffy slack …` | `fleetd/slack.md` |

Output follows `cli.md`. The dashboard (M4) calls the same functions.

### NixOS options

Options of the fleet role, in `nix/modules/daffy.nix`. Not definition
fields.

| option | default | meaning |
|---|---|---|
| `daffy.fleet.vmPoll` | `60s` | `supervision.vm_poll` |
| `daffy.fleet.silentAfter` | `90s` | `supervision.silent_after`; 3 × `replication.heartbeat` |
| `daffy.fleet.alertQuiet` | `10m` | `supervision.alert_quiet` |
| `daffy.fleet.providerDownAfter` | `2m` | `supervision.provider_down_after`: outage age before `provider_down` |
| `daffy.fleet.replicaWait` | `5s` | `proxy.replica_wait` (`fleetd/model-proxy.md`) |
| `daffy.fleet.upstream` | `https://llm.int.exe.xyz/openrouter/v1/messages` | model upstream |
| `daffy.fleet.publicUrl` | `https://<daffy.fleetVm>.exe.xyz` | the public port as Slack reaches it (`fleetd/slack.md`) |
| `daffy.fleet.slackUrl` | `https://slack.com` | Slack's web API and install pages |
| `daffy.fleet.exeApiUrl` | `https://daffy-exe-api.int.exe.xyz` | the `daffy-exe-api` integration |
| `daffy.fleet.notifyUrl` | `https://notify.int.exe.xyz/` | the `notify` integration |
| `daffy.fleet.diskAlert` | `10%` | free space on fleetd's data filesystem under which it raises `disk_low` |

Each option is the fleetd flag of the same name (`--vm-poll`,
`--public-url`, ...), with the same default.

## Functions

- `status(agent, inputs) -> Status`: the table above, pure.
- `children(agent, inputs) -> Vec<Child>`: each child of the agent, at
  every depth, with its kind, path, status, model, times, steps and
  cost ("Child status"), pure.
- `queue(agent, op, reason)`, `pending(agent, after) -> Vec<Command>`,
  `ack(id, seq)`.
- `command(agent, op, actor, reason)`: an operator's `pause`, `resume`
  or `compact`; a resume is refused under the kill switch, a stop or a
  hold (`fleetd/dashboard.md`, invariant 7).
- `command_to(path, op, actor, reason)`: `command` for the VM's agent, or
  for a running subagent of it (daffy-acac).
- `stop(agent, by, reason)`, `start(agent, by, reason)`, `stopped(agent)`.
- `acks::ack(alert_seqs, by, note)`, `acks::open(agent?)`.
- `alert(source, code, text)`: record, coalesce, push.
- `poll_vms()`, `probe_unit(agent)`: through `daffy-exe-api`.

## Invariants

1. Every change to the kill switch, the fleet budget or a hold is in
   `fleet_events` before it takes effect.
2. While the kill switch is on, no model call is forwarded, and every
   agent gets a `pause`.
3. Every `alert_raised` in a replica produces exactly one `alert` row.
4. A `resume` from fleetd never clears a pause by the operator or by
   agentd.
5. fleetd holds no model key, no exe.dev token and no Slack bot token.
   Its only channel secrets are the Slack app secrets of `fleetd/slack.md`.
6. A fleetd restart does not change any agent's log.
7. While an agent is held or stopped, no call of a descendant passes the
   model proxy or the gateway (M7, `core/children.md`, invariant 9).

## Failures

| Failure | Behavior |
|---|---|
| fleetd crash | systemd restarts it. Agents see unreachable and retry. Long-polls reconnect. |
| fleet VM down | Agents keep their logs and run tool steps. Model calls wait. The operator gets no alerts: `notify` lives on the fleet VM. Post-MVP: a watcher of fleetd. |
| `daffy-exe-api` fails | Status falls back to `silent` for silent agents. fleetd raises `exe_api_down` once per outage: the first failed call after one that answered. While it is open, an agent's `agent_down`, `replication_lag` and `channel_down` are recorded but not pushed (daffy-3666cd). |
| every agent silent at once | With two or more watched agents, when all of them are down in one look, fleetd raises one `fleet_silent` on the fleet instead of an `agent_down` per agent: no agent's own agentd is at fault. Each agent's `agent_down` surfaces when the operator acks `fleet_silent` and the agent is still down (daffy-3666cd). |
| `notify` fails | The `alert` row stays. fleetd records the failure (the error and the try count) as the row's delivery and retries the push with backoff; `daffy fleet alerts` shows each row's delivery: `pending`, `failed`, `rejected`, `pushed`, `quiet`, `acked` or `late`. A push that arrived but whose record in `fleet.db` failed stays `pending`: fleetd tries the record again with backoff, not the push. Only a fleetd crash between a push and its record pushes it twice. |
| the pusher cannot read or record | A read of the next row or a write of a delivery that fails writes one journal line per try (`alert_pusher: …`), and after 3 failures in a row raises `alert_push_stalled` on the fleet, at most one row per `alert_quiet`; the retries back off to 60 s. `daffy fleet status` shows the cursor's lag, so a stuck pusher is visible even before that alert (daffy-21a89e). |
| `notify` refuses a push | A body over 1800 bytes is cut before the push (notify took 1962 bytes and refused 4324, checked live 2026-11-07); the cut ends with `… (alert <seq> <agent> <code> cut: daffy fleet alerts)`, so the operator can find the row in `daffy fleet alerts`, which has the whole text. A 4xx other than 408 or 429 cannot succeed on a retry: the pusher writes one journal line (`alert_pusher: notify refused a push for good: …`), records the row's delivery as `rejected` with the error, and moves past it, so one row never holds up the rows after it (an alert refused for its length held every push for 45 h, seen live 2026-11-07). A 408, a 429, a 5xx or no answer is transient: the row stays first in line and is tried again with backoff (daffy-b1f115). |
| fleet.db corrupt | fleetd exits with 7. Agents keep running and wait on model calls. The operator restores the file from the exe.dev disk or rebuilds: definitions come back from each agent's last `definition_loaded`, replicas from `daffy replica rebuild`. |

## Tests

- Given the kill switch on, then the next model call of each agent is
  refused, each agent is paused by `Fleetd` within `definition.sync_wait`,
  and no new tool step starts (M3 test 11, M4 test 4).
- Given the kill switch cleared, then agents paused by the kill switch
  resume, and an agent paused by the operator stays paused.
- Given `daffy fleet hold a`, then `a` is paused and its model calls are
  refused, and agent `b` runs.
- Given `daffy fleet hold a` while `a` has a subagent and a subsession,
  then their model calls are refused `agent_stopped`, the subsession's
  unit is frozen, and the subagent is paused by `Parent`. Given `daffy
  fleet release a`, then all three run again (M7 done-when 7).
- Given a parent's replica with a `subsession_started` and no item, and
  one with a `lost` item, then `children` gives `running` and `lost`.
- Given agentd that exits with 7, then fleetd's status is `failed`, and one
  `agent_down` alert names `db_corrupt` and `daffy restore`.
- Given an agent that is added but never heard from, when
  `supervision.silent_after` passes, then its status is `silent` and no
  `agent_down` is raised; once it has made a request, a silence raises one.
- Given an agent that raises `poisoned`, then one `notify` push arrives
  with its text, and a fleetd restart does not push it again.
- Given an open `exe_api_down` and an agent's `agent_down`,
  `replication_lag` or `channel_down`, then that row is recorded with
  delivery `quiet` and notify gets no push for it, while a `budget` or a
  `disk_low` still pushes; once the operator acks `exe_api_down`, a new
  one of them pushes as usual, and an agent still down raises its
  `agent_down` again (daffy-3666cd).
- Given two watched agents that stop reaching fleetd in one look, then
  one `fleet_silent` is raised and no `agent_down`; after the operator acks
  it, each agent still down raises its own (daffy-3666cd).
- Given one agent down and no fleet outage alert, then its `agent_down`
  pushes as usual (daffy-3666cd).
- Given `notify` down, then the alert's delivery is `failed` with the
  error; once `notify` is back, it is `pushed`. A fleetd alert raised
  live is `pushed` (**live**: `vm-live` notify).
- Given an alert the operator acked before it was pushed, then notify
  gets no push for it, its delivery is `acked`, and the cursor moves past
  it (daffy-fd3dbb).
- Given one row 16 min old, or three rows due at one look, then notify
  gets one `daffy fleet: backlog` push naming the count and the codes, and
  each row's delivery is `late` (daffy-fd3dbb).
- Given `fleet.db` that refuses the cursor write, or an `alert_cursor`
  table that is gone, then the pusher writes a journal line per try and
  raises one `alert_push_stalled` row per `alert_quiet`; `daffy fleet
  status` shows `alert lag` and `--json` its `alert_cursor` (daffy-21a89e).
- Given an alert whose text is longer than notify takes, then its push
  is cut at a char boundary and arrives, ending with the row's seq, agent
  and code; given one notify answers 429, then its delivery is `failed`
  and the push is tried again; given one notify answers 400 or another
  4xx that is not 408 or 429, then its delivery is `rejected` and the
  next alert is `pushed` (daffy-b1f115).
- Given a push that arrives while `fleet.db` refuses its record, then the
  record is tried again and notify gets no second push.
- Given 10 bad Slack signatures for an agent, then fleetd raises
  `slack_bad_signature` and notify takes the JSON push (**live**).
- Given the same alert code from one agent twice within
  `supervision.alert_quiet`, then two rows and one push.
- Given the same fleetd alert code (such as `slack_bad_signature`) about
  one agent twice within `supervision.alert_quiet`, then one row and one
  push; after `alert_quiet`, a new row.
- Given under 10% free space on the fleet VM, then one `disk_low` alert
  on the fleet per hour.
- Given `--disk-alert 20%` and 15% free space on the fleet VM, then one
  `disk_low` alert whose limit is 20%.
- Given fleetd killed during a model call, when fleetd starts, then the
  call's row is closed, and the agent's step reruns and completes.
- Given a command queued while agentd is down, when agentd starts, then it
  applies the command and acks it.
- Given `daffy fleet pause pm/verifier` while `pm/verifier` runs, then
  only the poll with `x-daffy-agent: pm/verifier` gets the `pause` by
  `operator`, only its ack is accepted, and `pm`'s poll gets nothing
  (daffy-acac).
- Given `daffy fleet pause` of a subagent that ended, of a name the
  parent never started, or of a subsession's path, then it is refused
  and nothing is queued; given `pm` held, then `daffy fleet resume
  pm/verifier` is refused with the hold.
- Given a subagent's agentd whose poll answers commands of another
  agent, then it applies and acks none of them.
- Given a request that has no `X-Exedev-Source-Vm`, then no `/v1/…` path
  answers with data.

## Config

No definition fields: an agent must not change its own supervision. The
fleet VM is set by NixOS options ("Data", "NixOS options").

## Not in scope

- The dashboard: `fleetd/dashboard.md` (M4).
- A watcher of fleetd itself (human-spec: post-MVP).
- Backups of the fleet VM beyond the exe.dev disk.
