# fleetd/fleet-tools

The operator agreed F1-F3 on 2026-11-30 (R4 first step). Built: the
backend, `fleet.status`, `fleet.children` (daffy-10e22c), `fleet.alerts`
and `fleet.events` (daffy-42b09b) and the procedure tools
(`fleetd/procedures.md`, "Agent tools").

## Purpose

A built-in gateway backend `fleet`: read-only codemode tools that give a
granted agent the live fleet state fleetd already derives (agent status,
alerts, children, fleet events). First user: `daffy-pm`'s nightly check.

Why: on 2026-11-24 fleetd raised `replication_lag` and `agent_down` for
`daffy-pm`, and nobody acted for 6 days. The pushes went to the operator;
`daffy-pm` could not see them, so its reports said nothing.

Read-only is the first step, not a permanent rule. The procedure tools
are the first write tools: five catalog rows with `read_only = 0`, each
with a grant of its own, under the R3 security review (K12). Fleet
write tools (ack, hold, pause, resume) may come in a later R4 step, with
their own spec and review. Invariants 1 and 2 bind every tool but
those five.

Why a file of its own, not a section of `fleetd/gateway.md`: the backend
has its own data shapes, scoping and tests, and `gateway.md` is the MCP
path (431 lines). The gateway's checks, record and grants apply unchanged;
this file states only what differs. Its code is
`crates/core/src/fleet/gateway/builtin/` (catalog, scope, rendering: pure)
and `crates/fleetd/src/features/gateway/fleet/` (the IO).

## Data

### Built in, not an MCP server

The backend is in fleetd. No MCP server, no exe.dev integration, no
credential.

| option | verdict | why |
|---|---|---|
| built into fleetd | **chosen** | The data is in `fleet.db` and the replicas, which only fleetd reads (`0600`, `User=fleetd`). The functions exist: `status`, `children`, `acks::open`, the `fleet_alerts` and `fleet_log` ops (`fleetd/supervision.md`). No new process, port or secret. Works when exe.dev integrations are down, which is when alerts matter. |
| external MCP server behind an `http-proxy` integration | rejected | It needs the data: either a second reader of `fleet.db` (a new user with read access to every replica, against the `0600` layout) or a new fleetd HTTP API for it to call, with a credential for that API. The path would be fleetd → exe.dev → server → fleetd: two more hops and two more failure points for a read fleetd can answer itself. G4 is about external tools; fleet state is not external. |

So `fleet` is the first backend that is not MCP over HTTP. It amends
`fleetd/gateway.md`, "Not in scope" (first bullet) for this one backend.

### Backend row and catalog

fleetd owns the row. On start (after migrate, before the HTTP ports
open) it upserts:

```sql
INSERT INTO tool_backends (name, url, added_at, added_by)
VALUES ('fleet', 'fleetd:builtin', :now, 'fleetd')
ON CONFLICT(name) DO UPDATE SET url = 'fleetd:builtin', removed_at = NULL, removed_by = NULL;
```

then runs `refresh('fleet')` with the compiled tool list ("Tools"). Each
row has `read_only = 1`, but for the five procedure write tools. A tool in an older fleetd's list and not in this
one gets `gone_at`, as for any backend.

- `fleet` is a reserved backend name. `daffy tools backend add fleet …`
  exits 4 (`fleet is fleetd's built-in backend`), and so does `backend
  set fleet`. `daffy tools backend rm fleet` exits 4 (`fleet is built
  in: it cannot be removed`, hint `revoke its grants instead: daffy
  tools revoke <agent> 'fleet.*'`).
- The URL `fleetd:builtin` is exempt from `gateway.backend_hosts`. No
  other URL may use the `fleetd:` scheme.
- A refresh of `fleet` (start, `daffy tools refresh`, the dashboard,
  `gateway.refresh_every`) writes the compiled list. It cannot fail, so it
  never raises `tool_backend_down`.
- `daffy tools backends` shows `fleet  fleetd:builtin  <n> tools
  refreshed <time>`. The dashboard's `/tools` page shows it with Refresh
  and no Remove.
- `search_tools` finds the tools like any other, with each caller's grant
  status (G6).

### Grants

Grants are the gateway's, unchanged (`fleetd/gateway.md`, check 7). No
agent has them by default.

```
daffy tools grant daffy-pm 'fleet.*'
daffy tools revoke daffy-pm fleet.events --reason "..."
```

Each read tool has `read_only = 1`, so a subsession of a granted agent
may call it (check 8, A19). A child inherits its root's grants (A9).
`fleet.*` grants the procedure write tools too; grant the read tools by
name to leave them out.

### Scope

A caller with a grant reads the whole fleet: every agent's view, every
alert, every agent's children. That is what R4 asks of `daffy-pm`
("access to the whole fleet"). Grants have no per-call arguments
(`fleetd/gateway.md`, "Not in scope"), so a narrower scope would need a
second set of tools; see "Decisions" F1.

Never in an answer:

| not exposed | why |
|---|---|
| definitions (TOML), hooks, identity text | the operator's; only version numbers (`running`, `latest`) |
| log contents: events, inbox items, messages, `state.md`, archive, tool outputs, scripts | another agent's work and its senders' words; R4's log access is a later step |
| secrets and endpoints: integration secrets, integration URLs, backend URLs other than `fleet`, the exe.dev token | invariant 5 of `fleetd/supervision.md` |
| `login_refused` rows, dashboard users' emails | an actor `dashboard:<email>` is shown as `dashboard`; `alert_acks.by` too |
| journal lines beyond what an alert's text already holds | `probe_unit` output stays in fleetd |

An alert's `text` is passed whole: fleetd and agentd write it from
templates, and it is what the operator's push shows. It can hold the last
journal lines of an `agent_down`. The caller's model reads it as data.

### Tools

Inputs are JSON objects; unknown fields are refused. Times in outputs are
UTC RFC 3339 (as `search_tools`). Money is a decimal USD string (as
`daffy fleet status --json`). Each answer is the call's
`structuredContent`, so the script gets JSON (`core/codemode.md`,
"Script environment").

| tool | input | output |
|---|---|---|
| `fleet.status` | `{agent?: string}`: an agent, or a child path `<agent>/<name>`, `<agent>/sub-<step_id>` | no `agent`: `{at, kill_switch, fleet_budget, agents: [View]}`. An agent: one `View`. A child: one `Child` with `usage`. |
| `fleet.alerts` | `{open?: bool = true, since?: string, agent?: string, limit?: int = 50}`; `since` is RFC 3339 or a duration (`24h`, `7d`), default `24h`, ignored with `open: true`; `limit` at most `fleet_tools.max_rows` | `{alerts: [Alert], more: bool}`, newest first |
| `fleet.children` | `{agent: string}` | `{agent, children: [Child]}` |
| `fleet.events` | `{agent?: string, after?: int = 0, kinds?: [string], limit?: int = 50}` | `{events: [Event], last_seq: int}`, oldest first, `seq > after` |

`View` (one agent; the fields of `fleetd/supervision.md`, "Agent status"):

```json
{"agent":"daffy-pm","status":"silent","held":null,"stopped":null,"rejected":null,
 "vm":"running","unit":{"active_state":"active","sub_state":"running","result":"success","n_restarts":0,"exec_main_status":0},
 "last_contact":"2026-11-24T08:01:12Z","replicated_seq":40213,"agent_seq":40388,"lag":175,
 "running":12,"latest":12,"started":{"at":"2026-11-20T17:00:03Z","binary":"agentd 0.9.0"},
 "usage":{"calls":41,"cost":"1.92","input_tokens":0,"output_tokens":0,"cache_read":0,"cache_write":0,"cache_hit_rate":0.93},
 "upstream":"Anthropic",
 "open_alerts":["agent_down","replication_lag"]}
```

`held`, `stopped` and `rejected` are the mark's reason or `null`. `unit`
is `null` while fleetd has not probed the unit. `usage` covers the last
24 h. `upstream` is the upstream that served the agent's most recent
`model_calls` row of the last 24 h that reported one (`fleetd/model-proxy.md`,
"Calls table"), not the definition's `provider.upstream`; the field is
left out when no call of that window reported one (daffy-3792a0).
`open_alerts` is the code of each open alert of the agent and its
children, once each.

`Alert`:

```json
{"seq":9120,"raised_at":"2026-11-24T08:02:40Z","agent":"daffy-pm","code":"replication_lag",
 "text":"...","delivery":"pushed","acked":null}
```

`agent` is the agent or child path, `null` for the fleet. `delivery` is
`pending`, `failed`, `rejected`, `pushed`, `quiet`, `acked`, `late` or
`done`, the state of its push. `acked` is `{at, by, note}` or `null`
(open).

`Child`: the row of `daffy fleet children --json` (`path, kind, context,
status, model, upstream, started_at, ended_at, steps, cost, worktree`),
with times as RFC 3339 and `cost` in USD. `upstream` is the upstream that
served the child's most recent call that reported one; the field is left
out when none did (daffy-3792a0).

The procedure tools (`fleet.proc_*`) are in `fleetd/procedures.md`,
"Agent tools".

`Event`: `{seq, at, kind, actor, agent, payload}` of one `fleet_events`
row. Only these kinds are returned; a `kinds` entry outside the list is
an error:

```
fleetd_started kill_switch_set kill_switch_cleared fleet_budget_set
agent_held agent_released agent_stopped agent_started
command_queued command_applied alert alert_acked
definition_saved restore_started replica_rebuilt
tool_granted tool_revoked tool_backend_added tool_backend_removed tool_catalog_refreshed
```

### Call path

The call is a gateway call (`fleetd/gateway.md`, "Call"): checks 1-8,
the key, the `gateway_calls` row, the agent's `gateway_call_started` and
`gateway_call_completed`. Only the send differs: for a `Target` whose URL
is `fleetd:builtin`, fleetd runs the read on a reader of `fleet.db`
instead of an MCP `tools/call`, bounded by `gateway.call_timeout`.

| read | `state` | `outcome` |
|---|---|---|
| answered | `done` | `ok`, the JSON above |
| bad input, unknown agent or child, kind not in the list | `done` | `tool_error`, the text below |
| `fleet.db` or a replica cannot be read | `done` | `backend_failed`: nothing changed, the call may be made again |
| no answer in `gateway.call_timeout` | `unknown` | `unknown` |

A replay of a key gets the stored answer, so a script replayed after a
crash sees the state at the first run, not now. That is G1.

### Audit

Each call is one `gateway_calls` row with its key, tool, outcome, result
(capped at `gateway.max_result`) and duration, and the two events in the
caller's log. `daffy tools calls <agent>` and the dashboard's
`/agents/<a>/tools` list them. A read adds no `fleet_events` row: it
changes nothing, and a nightly read would make `fleet_events` grow with
no decision in it.

### Errors

Each `tool_error` text names the fix (README, "Errors"):

| case | text |
|---|---|
| unknown field | `fleet.<tool> takes <fields>; got <field>` |
| unknown agent | `no agent <name>. Agents: <names>` |
| unknown child | `<agent> has no child <path>. Call fleet.children {"agent":"<agent>"}` |
| bad `since` | `since <value> is not RFC 3339 or a duration such as 24h` |
| `limit` over the cap | `limit <n> is over <max_rows>. Page with after (fleet.events) or since (fleet.alerts)` |
| kind not in the list | `kind <k> is not readable. Kinds: <list>` |
| missing field | `fleet.<tool> needs <field>: <its description>` |
| `limit` of `fleet.proc_runs` over the cap | `limit <n> is over 200. Narrow the runs with name or status` |

## Functions

- `builtin::catalog() -> Vec<Tool>`: the compiled list.
- `builtin::parse(tool, args, max_rows) -> Result<Call, String>`: the
  input, or the `tool_error` text; `max_rows` is fleetd's
  `fleet_tools.max_rows`, the cap of `fleet.alerts` and `fleet.events`.
  Pure.
- `builtin::render(data) -> Value`: the output JSON from an op's: times
  as RFC 3339, `cost` in USD, actors redacted. Pure.
- `fleet::call(fleet, caller, tool, args) -> Reply` (fleetd): the IO,
  through the functions of `fleetd/supervision.md` ("Functions") and of
  `fleetd/procedures.md`.
- `builtin::ensure(db)`: the start upsert and refresh;
  `builtin::refresh(tx, actor)`: any later refresh.

## Invariants

1. No `fleet.*` call changes `fleet.db` other than its `gateway_calls`
   row, or any replica. Amended (K12): `fleet.proc_run`, `proc_cancel`,
   `proc_save`, `proc_revert` and `proc_delete` change the procedure
   tables, as their `daffy proc` commands do, by `agent:<name>`.
2. Every `fleet.*` catalog row has `read_only = 1`, but for those five.
3. No `fleet.*` answer holds a definition, a log event's payload, an
   inbox item, `state.md`, a secret or a dashboard user's email.
4. A `fleet.*` call passes the same checks 1-8 as any gateway call: no
   answer without a grant, under the kill switch, or for a held agent.
5. The `fleet` backend row exists after every fleetd start, and `backend
   rm` cannot remove it.

## Failures

| Failure | Behavior |
|---|---|
| `fleet.db` busy or a replica unreadable | `backend_failed`; the script may retry. A missing replica is no failure: the view has `replicated_seq` 0, as `daffy fleet status`. |
| An older fleetd's tool is gone | `gone_at` at start; a call answers `gone`. |
| An operator backend named `fleet` exists before the upgrade | The start upsert takes the row over; its MCP tools get `gone_at`; the `tool_backend_added` row (actor `fleetd`) records it. |
| A large fleet | Answers are cut at `gateway.max_result`; `limit` and `fleet_tools.max_rows` bound rows. |

## Tests

- Given a fresh `fleet.db`, when fleetd starts, then `daffy tools
  backends` lists `fleet` with its 13 tools (the read tools `ro`).
- Given `daffy tools backend rm fleet`, then it exits 4 with the revoke
  hint, and the row stays.
- Given no grant, then `search_tools "fleet alerts"` shows `fleet.alerts:
  not granted` with `daffy tools grant <agent> fleet.alerts`, and a call
  answers `not_granted`.
- Given `fleet.*` granted to `pm` and an open `agent_down` for `pm`,
  then `fleet.alerts {}` answers it with `code`, `agent`, `raised_at`
  and `text`, and `fleet.status {"agent":"pm"}` has `agent_down` in
  `open_alerts`.
- Given an acked alert, then `fleet.alerts {}` leaves it out and
  `fleet.alerts {"open":false,"since":"7d"}` has it with `acked`.
- Given a subsession of `pm`, then its `fleet.status` call answers `ok`
  (read-only, A19).
- Given a key answered once, when the state changes and the key is sent
  again, then the answer is the stored one.
- Given an alert acked from the dashboard, then `fleet.alerts` shows
  `acked.by` `dashboard`, with no email; `fleet.events` shows the
  `alert_acked` row with actor `dashboard`, and has no `login_refused`.
- Given `fleet.events {"kinds":["login_refused"]}`, then `tool_error`
  with the list of kinds.
- Given `fleet.status {"agent":"nope"}`, then `tool_error` that lists
  the agents.
- Given the kill switch on, then a `fleet.*` call is refused
  `kill_switch`, as any call.
- Given a `fleet.*` call, then `fleet.db` has one new `gateway_calls`
  row and no new `fleet_events` row.
- Given a `model_calls` row of `pm` whose response named its upstream,
  then `fleet.status {"agent":"pm"}` and `fleet.children {"agent":"pm"}`
  answer that `upstream`; given no such row, the field is absent
  (daffy-3792a0).
- **live** `fleet-tools-pm`: `daffy-pm`'s nightly check has a codemode
  step with `fleet.alerts` and `fleet.status` calls that answer `ok`.

## Config

The definition has no fleet tools field: an agent must not widen its own
view. fleetd's setting is a NixOS option of the fleet role.

### NixOS options

| option | default | meaning |
|---|---|---|
| `daffy.fleet.fleetToolsMaxRows` | `200` | `fleet_tools.max_rows`: the highest `limit` of `fleet.alerts` and `fleet.events` |

## Decisions

Agreed by the operator on 2026-11-30, as proposed:

- F1: scope. Proposed: a grant reads the whole fleet. Option: a grantee
  reads only its own lineage unless granted a separate `fleet.*_all`.
- F2: alert text. Proposed: passed whole, journal lines of `agent_down`
  included. Option: drop the journal lines.
- F3: a built-in backend in fleetd, not an MCP server ("Built in, not an
  MCP server").

## Not in scope

- Fleet writes: ack, hold, pause, resume, kill switch. A later R4
  step, with the R3 security review (see Purpose). The procedure write
  tools are in `fleetd/procedures.md`.
- Log reads of another agent (events, inbox, `state.md`), definitions
  and their diffs.
- Live push of alerts to an agent (an inbox item per alert). The agent
  polls with `fleet.alerts`.
- Per-agent scoping in grants.
