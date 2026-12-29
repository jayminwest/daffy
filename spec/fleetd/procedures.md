# fleetd/procedures

Status: approved by the operator on 2026-12-04 (daffy-b7aca2; decisions
K1-K14), except K14, which waits on Q9 (`open.md`). Built by daffy-0cb119 (storage, CRUD, `daffy
proc`), daffy-858c3d (run VMs), daffy-02b2fb (the options), daffy-40e261 (lost passes, fork),
daffy-f565dd (schedule, manual), daffy-8f2a87 (event triggers, the
trigger URL, notify; not the agent tools, which wait on the `fleet`
backend), daffy-5e2558 (budgets) and daffy-495273 (dashboard).
The file and the script are `core/procedure.md`.

## Purpose

fleetd stores every version of every procedure, owns its triggers,
and runs each run on throwaway exe.dev VMs that it creates and deletes.
The run's journal, its call logs and its result stay in fleetd after
the VMs are gone.

## Data

### Tables

In `fleet.db` (`fleetd/supervision.md` owns the file). `runs` and
`run_calls` are the schema `procedure_runs` in
`daffy_core::procedure::runs` (daffy-305601), which the procedures
feature registers. `run_passes` is the schema `procedure_vms` in
`daffy_core::procedure::passes` (daffy-858c3d), which fleetd's feature
`procedure_vms` registers with the sweep. `schedule_state` is the schema
`procedure_schedules` in `daffy_core::fleet::procedures::schedule`
(daffy-f565dd), which fleetd's `proc_runner::schedule` registers.

```sql
CREATE TABLE procedures (
  name        TEXT PRIMARY KEY,      -- [a-z0-9-]+, at most 40
  created_at  INTEGER NOT NULL,
  created_by  TEXT NOT NULL,         -- actor (fleetd/supervision.md)
  enabled     INTEGER NOT NULL DEFAULT 1,
  deleted_at  INTEGER,               -- rm: no triggers, no new runs; the rows stay
  deleted_by  TEXT
);

CREATE TABLE procedure_versions (
  procedure   TEXT NOT NULL REFERENCES procedures(name),
  version     INTEGER NOT NULL,      -- 1, 2, 3, ... per procedure, no gaps
  text        TEXT NOT NULL,         -- the file, byte for byte
  sha256      TEXT NOT NULL,         -- of text
  meta        TEXT NOT NULL,         -- JSON: procedure::parse's meta, defaults applied
  saved_at    INTEGER NOT NULL,
  saved_by    TEXT NOT NULL,         -- operator, dashboard:<email>, agent:<name>, revert
  comment     TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (procedure, version)
);

CREATE TABLE procedure_caps (        -- the operator's; no text and no agent sets them
  procedure   TEXT PRIMARY KEY REFERENCES procedures(name),
  daily_cost  INTEGER,               -- USD micros over a rolling 24 h; NULL: none
  models      TEXT,                  -- JSON list of model ids; NULL: any
  set_at      INTEGER NOT NULL,
  set_by      TEXT NOT NULL
);

CREATE TABLE procedure_tokens (      -- trigger URL tokens
  id          INTEGER PRIMARY KEY,
  procedure   TEXT NOT NULL REFERENCES procedures(name),
  hash        TEXT NOT NULL UNIQUE,  -- sha256 of the token
  prefix      TEXT NOT NULL,         -- its first 8 characters, to name it
  created_at  INTEGER NOT NULL,
  created_by  TEXT NOT NULL,
  revoked_at  INTEGER,
  revoked_by  TEXT
);

CREATE TABLE schedule_state (
  procedure   TEXT NOT NULL,
  idx         INTEGER NOT NULL,      -- the entry of meta.trigger.schedule
  last_fire   INTEGER NOT NULL,      -- ms of the last fire handled (run or skip)
  PRIMARY KEY (procedure, idx)
);

CREATE TABLE runs (
  id          INTEGER PRIMARY KEY,
  procedure   TEXT NOT NULL REFERENCES procedures(name),
  version     INTEGER NOT NULL,
  trigger     TEXT NOT NULL,         -- manual | schedule | agent | url | fleet | slack | fork
  actor       TEXT NOT NULL,         -- who or what started it
  input       TEXT NOT NULL,         -- JSON (core/procedure.md, "Input")
  seed        BLOB NOT NULL,         -- 32 random bytes; a fork copies its parent's
  depth       INTEGER NOT NULL DEFAULT 0, -- runs that led to this one ("Loops")
  parent_run  INTEGER REFERENCES runs(id),  -- fork: the run it came from
  fork_at     INTEGER,               -- fork: the first call that runs fresh
  epoch       INTEGER NOT NULL DEFAULT 1,   -- + 1 at each restart
  status      TEXT NOT NULL,         -- queued | starting | running | succeeded | failed | cancelled
  error_code  TEXT,                  -- failed or cancelled: "Run errors"
  error       TEXT,
  result      TEXT,                  -- succeeded: the script's value, JSON
  cost_micros INTEGER NOT NULL DEFAULT 0,
  queued_at   INTEGER NOT NULL,
  started_at  INTEGER,               -- first starting since queued or resumed: the timeout's start
  ended_at    INTEGER
);

CREATE TABLE run_passes (
  run         INTEGER NOT NULL REFERENCES runs(id),
  pass        INTEGER NOT NULL,      -- 1, 2, ... per run
  epoch       INTEGER NOT NULL,
  vm          TEXT NOT NULL,         -- <daffy.fleetVm>-r<run>-pass<pass>
  runtime     TEXT,                  -- the runner's runtime string, at its first request
  created_at  INTEGER NOT NULL,
  first_seen  INTEGER,               -- the runner's first GET /v1/proc/run
  heartbeat   INTEGER,
  ended_at    INTEGER,
  end         TEXT,                  -- done | lost | vm_failed | cancelled | stale
  vm_removed  INTEGER,               -- rm through daffy-exe-proc succeeded
  PRIMARY KEY (run, pass)
);

CREATE TABLE run_calls (             -- the journal (core/procedure.md, "The journal")
  run         INTEGER NOT NULL REFERENCES runs(id),
  epoch       INTEGER NOT NULL,
  n           INTEGER NOT NULL,
  kind        TEXT NOT NULL,         -- agent | step | execute
  name        TEXT NOT NULL,
  args        TEXT NOT NULL,         -- JSON
  args_hash   TEXT NOT NULL,
  state       TEXT NOT NULL,         -- started | done
  outcome     TEXT,                  -- ok | error
  error_code  TEXT,
  error       TEXT,                  -- outcome error: its message
  result      TEXT,                  -- JSON, capped at daffy.fleet.proc.maxResult
  pass        INTEGER NOT NULL,      -- 0: a fork's copy
  tries       INTEGER NOT NULL DEFAULT 1,
  started_at  INTEGER NOT NULL,
  ended_at    INTEGER,
  copied_from INTEGER,
  PRIMARY KEY (run, epoch, n)
);

CREATE TABLE run_logs (
  run         INTEGER NOT NULL REFERENCES runs(id),
  seq         INTEGER NOT NULL,      -- 1, 2, ... per run
  pass        INTEGER NOT NULL,
  after       INTEGER NOT NULL,      -- calls answered when it was written
  ts          INTEGER NOT NULL,
  stream      TEXT NOT NULL,         -- out | err
  line        TEXT NOT NULL,
  PRIMARY KEY (run, seq)
);
```

- Versions are as definitions' (`fleetd/definitions.md`): never updated
  or deleted, a revert is a new version with `saved_by = revert`, and
  the glossary form is `v<n> (sha256:<12 hex>)`. fleetd never edits the
  text: a procedure has no `version` line.
- A run pins its `version`, `input` and `seed` at queue time. They never
  change.
- Each agent call's log is a replica, `replicas/<path>.db` (`run-<id>/c<n>-<k>`,
  `run-<id>/e<epoch>-c<n>-<k>` from epoch 2),
  written by the replication path of `agentd/replication.md` with the
  call path as `x-daffy-agent` (`core/procedure.md`, "Call path") and
  `agent.parent` = `run-<id>`. fleetd takes a `/v1/replica…` request of
  caller `Run(run, pass)` only from the run's live current pass (else
  409 `stale_pass`) and only for the path of an agent call of the
  current epoch (an earlier epoch's path is `wrong_agent`), `Started` or `Done`, whose `tries` is `k` (else 409
  `wrong_agent`; the script's own path has no log). An ended run is no
  refusal here: a call's log may push its tail after its result.
  Nothing is deleted when the run ends.
- Every change to the tables above but `run_calls`, `run_logs` and
  `run_passes.heartbeat` is a `fleet_events` row with its actor:
  `procedure_saved`, `procedure_deleted`, `procedure_restored`, `procedure_enabled`,
  `procedure_disabled`, `proc_cap_set`, `proc_token_added`,
  `proc_token_revoked`, `run_queued`, `run_refused`, `run_resumed`, `run_pass_started`,
  `run_pass_ended`, `run_ended`, `proc_vm_removed`.

### Save checks

A save (add, push, revert, an agent's `fleet.proc_save`) is valid if:

1. `procedure::parse` accepts it (`core/procedure.md`), and meta
   `name` is the procedure's name.
2. Each `trigger.agents` name and each `agent:<name>` in `notify` is an
   agent in `agents`; each `trigger.slack` `agent` has a `registered`
   Slack app (`fleetd/slack.md`); each `trigger.fleet` `kind` is in
   "Triggers"; `vm.size` is in `daffy.fleet.proc.sizes`;
   `limits.timeout` is at most `daffy.fleet.proc.maxTimeout`.
3. `procedure::check_script` passes: the file compiles as a module
   with a default export (`QuickJS`, in fleetd's process, running
   none of it).
4. The text differs from the latest version. An equal text is not an
   error: the save returns the latest version and adds no row.

A failed save adds no row, and lists every error, one per line, with
the field, the value and the valid values (O12). Checks 1 to 4 are
`fleet::procedures::check` and the save around it (daffy-c0919b), with
the fleet's options as `Rules` (`sizes`, `maxTimeout`, `maxFile`); the
Slack app check of 2 reads the `slack` feature's `slack_apps` (daffy-0cb119).
`trigger.slack[].match` is not yet checked as a regex: no crate of the
workspace has a regex engine. A save never changes a run that is queued
or running: each run keeps its version.

### Deleted procedures

`daffy proc rm` sets `deleted_at` and `deleted_by` (`procedure_deleted`);
no row is removed. It exits 4 while a run of the procedure has not ended.
A deleted procedure:

- has no triggers and no new runs, and `ls` omits it;
- stays readable: `show`, `log`, `diff`, `runs` and `status` work as
  before, so its runs keep their versions;
- refuses `push`, `revert`, `enable`, `disable` and a second `rm`:
  `not_found` (exit 3), hint `daffy proc add`;
- comes back with `add` of its name: the tombstone is cleared
  (`procedure_restored`), `enabled` stays as it was, and the file is
  saved as its next version (no row when it equals the latest). The
  version numbers go on: a name is never reused with a fresh history.

### Run lifecycle

```
queued ─▶ starting ─▶ running ─▶ succeeded | failed | cancelled
             ▲            │
             └── lost ────┘   (on_lost resume or restart, within limits.max_passes)
```

| status | means | leaves when |
|---|---|---|
| `queued` | waits for `limits.concurrency` of its procedure, or `daffy.fleet.proc.maxVms` of the fleet | a slot is free (oldest `queued_at` first, fleet-wide); cancel |
| `starting` | fleetd creates the pass's VM and waits for the runner | the runner's first `GET /v1/proc/run` (`running`); `daffy.fleet.proc.bootTimeout` (the pass ends `vm_failed`) |
| `running` | the runner runs the script | the runner ends the run; the pass is lost; timeout; budget; cancel |
| `succeeded` | the script returned; `result` holds its value | never |
| `failed` | `error_code` and `error` say why ("Run errors") | `daffy proc resume` makes it `queued` again, for the codes that allow it |
| `cancelled` | the operator, an agent tool or the kill switch cancelled it | `daffy proc resume`, as `failed` |

At each terminal status, fleetd ends the current pass, removes its VM
("Run VMs"), appends `run_ended` and notifies ("Notify"), in that
order. A model or gateway call of an ended run is refused `run_ended`.

### Run errors

| `error_code` | from | resumable |
|---|---|---|
| `script_error`, `bad_result`, `script_invalid` | the script (`core/procedure.md`, "Failures") | no: fix and fork |
| `journal_diverged`, `too_many_calls` | the replay decision | no: fork |
| `lost` | a lost pass with `on_lost = fail`, or `limits.max_passes` reached | yes |
| `vm_failed` | `limits.max_passes` reached by passes that never ran a call | yes |
| `timeout` | `limits.timeout` since `started_at` | yes |
| `budget` | a model call refused `run_budget`, `proc_budget` or `fleet_budget` ("Budgets") | yes |
| `kill_switch` (cancelled) | the kill switch was set | yes |
| `operator` (cancelled) | `daffy proc cancel`, the dashboard, `fleet.proc_cancel` | yes |

`daffy proc resume <id>` queues a resumable run again: a new pass, the
same epoch and journal, a new `started_at`. Any other code exits 4 with
the fork hint. `max_passes` counts the passes since the last queue.

### Lost passes

A pass is lost when, while its run is `running`:

- fleetd has no heartbeat from it for `daffy.fleet.proc.lostAfter`
  (after a start of fleetd, counted from that start), or
- exe.dev's `ls` does not list its VM, or
- its runner reports a crash of its child (`POST /v1/proc/end` with
  `lost`).

fleetd then ends the pass `lost`, removes its VM, and follows the
version's `on_lost` (K5):

| `on_lost` | does |
|---|---|
| `resume` (default) | a new pass on a new VM, the same epoch. The new runner replays the journal: a `Done` call is answered from it, a `Started` one is run again or resent (`core/procedure.md`, "The replay decision"). |
| `restart` | `epoch` + 1 and a new pass: the script runs from the top with an empty journal. The old epoch's entries and logs stay for the dashboard. Execute keys hold the epoch, so the old epoch's writes are not answered from the gateway's record: they run again. |
| `fail` | the run fails `lost`. |

A pass lost before its first call report has nothing to replay: fleetd
starts the next pass whatever `on_lost` says. Every case stops at
`limits.max_passes` (`lost`, or `vm_failed` when no pass ran a call).

### Fork

K6. `daffy proc fork <id> --at <n> [--version <v>]`: a new run, `trigger =
fork`, `parent_run = id`, `fork_at = n`, the parent's `input` and
`seed`, and the parent's version or `v`. Its epoch 1 journal is
`procedure::fork` of the parent's current epoch: calls `1..n-1`, copied
`Done`. Calls from `n` run fresh, with the new run's keys. The parent
must be `succeeded`, `failed` or `cancelled`; `n` is 1 to its last call
+ 1. With another version, the new script must make calls `1..n-1` as
the parent did, or the fork fails `journal_diverged` at the first
that differs.

### Run VMs

One exe.dev VM per pass (K4). fleetd manages them through the
integration `daffy-exe-proc` (K10): `http-proxy` to `https://exe.dev`
(fleetd posts to `/exec`), bearer an exe.dev API token with `cmds =
["new", "rm", "ls"]`, bound to `tag:daffy-proc` if exe.dev can bind a
token to a tag (check first). `daffy-exe-api` and its token (P9, P11)
do not change.

- **Name and tag.** `<daffy.fleetVm>-r<run>-pass<pass>`, with `--tag
  daffy-proc`. fleetd makes no other VM and removes only a VM that has
  that tag and a name of that form (invariant 1). The pass part is
  `-pass<n>`, not `-p<n>`: exe.dev refuses a name that ends
  `-p<digits>` (422, `this VM name is not available`).
- **Create.** `new --name <vm> --image <daffy.fleet.proc.image>:<sha12>
  --registry-auth <credential> --tag daffy-proc`, plus the flags that
  `vm.size` stands for in `daffy.fleet.proc.sizes`: `--cpu <n>`,
  `--memory <n>GB`, `--disk <n>GB`, each only when the size sets it.
  exe.dev's `new` has no size flag (`ssh exe.dev help new`), so a size
  is a name for these three; a size that sets none passes none, and
  exe.dev uses the plan's defaults. A version whose `vm.size` the fleet
  no longer has fails as a failed `new` does (`vm_failed`). `sha12` is fleetd's own build: a pass runs the build that
  fleetd runs. The registry credential is a file on the fleet VM
  (`LoadCredential`, as `github-app.pem`, I1); it never reaches a VM.
- **Role `proc`.** A third NixOS system, `nixosConfigurations.proc`
  (daffy-858c3d, `agentd/vm.md`): agentd, the tool user, the nftables
  rule of the agent role, and the unit `daffy-proc.service`: `agentd
  proc --fleetd <daffy.fleetdUrl> --tool-user agent`, `Restart=no`. The
  integration `fleetd` is attached to `tag:daffy-proc` too; no other
  integration is.
- **The disk.** A pass's disk is new and dies with the VM. The calls'
  data directories are under `/var/lib/daffy-proc` (`0710 daffy:agent`,
  made by the role). agentd holds no capability to chown, so a call's
  `work/` and `state/` (its `state.md`, which the tool user makes) are
  agentd's with the tool user's group and `0770`, and the
  directories above it `0710` with that group. Each agent
  call gets its own workdir, removed at its end (`core/procedure.md`,
  invariant 8), so no call can come to depend on another's files, and
  a resume on a new disk behaves as the first pass did. Work leaves a
  run as values or through `execute`.
- **Remove.** `rm <vm>` when the pass ends. A failed `rm` is retried by
  the sweep. A pass that ends while its `new` runs (a cancel) has its VM
  removed as soon as `new` returns, not at the sweep.
- **Sweep.** At start and every `daffy.fleet.proc.sweepEvery`: `ls
  --json`, then `rm` each VM with tag `daffy-proc` and a name of the
  form whose pass is not live (ended, or no such row). Each removal is
  a `proc_vm_removed` row; one that was not a pass fleetd had ended
  raises `proc_vm_orphan`. A sweep's `ls` is tried three times, 5 s
  apart, until the outage's alert is raised: the first sweep of a start
  can come before the fleet VM's network or its integration is up.
- **Caps.** At most `daffy.fleet.proc.maxVms` passes in `starting` or
  `running` at once. A run waits `queued` for a slot.

### Runner API

On port 8000 (`fleetd/auth.md`). A request whose `X-Exedev-Source-Vm`
is the VM of a pass is caller `Run(run, pass)`, sorted before `Agent`
(amends `fleetd/auth.md`, "Caller"). It may use `/v1/proc/…`,
`/v1/replica…`, `/v1/messages` and `/v1/tools/…` only; any other path
is 403 `run_not_allowed`. A pass that is not its run's current one gets
409 `stale_pass` on every path, and its runner stops (a zombie VM after
a lost pass reports nothing).

| request | answer |
|---|---|
| `GET /v1/proc/run` | `{run, pass, epoch, procedure, version, script, input, seed, started_at, limits: {parallel, timeout_ms}, heartbeat_ms}` (`seed` hex); the run moves to `running`. The runner needs no journal: each report's decision carries the answer |
| `POST /v1/proc/heartbeat {runtime}` | 200, or 409 `stale_pass` / `run_ended` |
| `POST /v1/proc/calls/<n> {kind, name, args, args_hash}` | `{decision, done?, tries?, definition?, prompt?}`: `procedure::decide` on the journal (`core/procedure.md`); `decision` is `run`, `run_again`, `resend` or `answer` (with `done`: `{outcome, result?, ended_at}`). `Run` and `RunAgain` commit the entry before the answer; for an agent call `tries` is its `k` (its log is `run-<id>/c<n>-<k>`, `run-<id>/e<epoch>-c<n>-<k>` from epoch 2), `definition` the call definition and `prompt` its prompt. 409 `diverged` or `too_many` fails the run. |
| `POST /v1/proc/calls/<n>/done {outcome, result \| error}` | 200. The entry is `Done`, with `ended_at` = now; the answer gives `ended_at` for the script's clock. |
| `POST /v1/proc/logs {lines}` | 200. The lines go to `run_logs` with the caller's pass, each cut at 4 KB; it counts as a heartbeat. Until retention is designed (daffy-c62306) a run keeps at most 10000 lines, the last a marker that says the log was cut |
| `POST /v1/proc/end {ok, result} \| {error: {code, message}} \| {lost}` | 200. The run ends, or the pass is lost. |

For an agent call, fleetd builds and checks the call definition before
it answers `Run`: `procedure::call_definition` with the base agent's
latest text, then the caps' `models`. A failure is the call's `Done`
`Error` (`bad_args`, `model_not_allowed`), answered at once. A procedure
with no caps row has no caps; caps fleetd cannot read are an error (500,
which the runner retries; 503 `unavailable` at the model proxy), never
`model_not_allowed`.

A step's value or a call's result over `daffy.fleet.proc.maxResult` bytes
of JSON is stored as the error `bad_value`; a run result over it fails
the run `bad_result`. A repeat of `…/done` for a `Done` call answers
its `ended_at` again.

### Model proxy and gateway

A `Run` caller's calls go through the checks of `fleetd/model-proxy.md`
and `fleetd/gateway.md` with these changes. daffy-4812da made the
amendments to those files and `fleetd/auth.md` (caller `Run`, 403
`run_not_allowed` off its paths); daffy-5e2558 added `run_budget`,
`proc_budget` and the caps' `models` (refusal `model_not_allowed`). A
pass that is not the run's live one gets 409 `stale_pass` on these paths
too.

| check | for a `Run` caller |
|---|---|
| caller | `x-daffy-agent` is an agent call's path of this run and its current epoch (`core/procedure.md`, "Call path"), with call `n` a `Started` agent entry whose `tries` is `k`; or, for the gateway, `run-<id>` itself for a script's `execute`. Else `wrong_agent`. |
| kill switch | as for agents |
| hold | none: a run is cancelled, not held. An ended run: `run_ended` |
| logged step | the call path's replica (model, gateway in an agent call); the journal entry `n`, `Started`, `Execute`, with the body's tool and `args_hash` (a script's `execute`) |
| definition | the call's log's `definition_loaded`; its model in the caps' `models`, else `model_not_allowed` |
| budget | `run_budget`, `proc_budget`, `fleet_budget` ("Budgets") |
| grants | `proc:<name>`'s rows of `tool_grants`: `daffy tools grant proc:<name> <pattern>`. No agent's grants apply. |
| reads only | an agent call's path: only `read_only` tools, else `writes` (K7). A script's `execute` may write. |

`model_calls.agent` and `gateway_calls.agent` hold the call path or
`run-<id>`; the gateway key of an `execute` is
`run-<id>/<epoch>/0/<n>`.

### Budgets

| budget | where | refusal |
|---|---|---|
| per run | `limits.cost` of the procedure's latest version (a push raises it for a run not ended, so `daffy proc resume` runs on) | `run_budget` |
| per procedure | `procedure_caps.daily_cost`, rolling 24 h over every run of it | `proc_budget` |
| fleet | the fleet budget (`fleetd/model-proxy.md`) | `fleet_budget` |

- A run's cost is the sum of `model_calls.cost_micros` whose `agent` is
  `run-<id>` or starts with `run-<id>/` (the roll-up of A10), all time;
  a call in flight counts as for an agent's budget. `runs.cost_micros`
  holds the finished calls' sum for the dashboard; fleetd sets it as each
  call of the run ends (no event: it is a roll-up).
- A budget refusal ends the run: fleetd answers the call with the
  refusal, then fails the run `budget` with the refusal's text (K11).
  There is no wait and no auto resume; `daffy proc resume` runs it on
  after the operator raises the budget.
- A run's spend does not count against any agent's `limits.daily_cost`.
  It counts against the fleet budget.
- Refusal text, for example: `run_budget: run 42 of nightly-review spent $2.01. Its limits.cost is $2.00. Raise limits.cost (daffy proc push), then daffy proc resume 42.`
  and `proc_budget: procedure nightly-review spent $5.00 in the last 24 h. Its daily_cost cap is $5.00. Raise it with daffy proc cap nightly-review --daily <usd> or turn it off with --daily off, then daffy proc resume 42.`

### Triggers

K9. Each trigger either queues a run (`run_queued`) or refuses with a code
(`run_refused {procedure, trigger, code}`), in one transaction. No
trigger starts a run while the kill switch is on (`kill_switch`), or of
a procedure that is disabled (`disabled`) or deleted (`not_found`), or
past `limits.queue_max` (`queue_full`), or past `daffy.fleet.proc.maxDepth`
(`too_deep`). Refusals of the url, fleet and slack triggers write at
most one row per procedure and code per `supervision.alert_quiet`.

| trigger | how | checks |
|---|---|---|
| manual | `daffy proc run`, the dashboard's Run (`POST /procedures/<name>/run {args?, back?}`, `args` JSON text, default `{}`; 303 to `back` or `/runs/<id>`, 404 for an unknown procedure, else 409 with the refusal) | the operator |
| schedule | every 15 s and at its start, fleetd queues each due entry of each enabled procedure's latest version (by `fleetd`), after it sets the entry's `last_fire` | a fire within 90 s of now is on time and runs. Older fires were missed (fleetd down, kill switch: nothing is due while it is on): with `catch_up`, one run for the last one; else none, and a `schedule_missed {procedure, at, count}` row. A save that changes the entry sets its `last_fire` to the save's time: no burst. A disabled procedure's fires pass with no run and no row. A second fire while a run is live queues behind it within `limits.concurrency` and `limits.queue_max`. |
| agent | the fleet tool `fleet.proc_run {name, args}` ("Agent tools") | the agent holds the grant, and is in `trigger.agents` |
| url | `POST /proc/<name>` on the public port 8001 ("Trigger URL") | a token of the procedure, `trigger.url = true` |
| fleet | each `fleet_events` row fleetd appends is matched against each enabled procedure's `trigger.fleet` | `kind` is one of `alert`, `alert_acked`, `agent_held`, `agent_released`, `agent_stopped`, `agent_started`, `definition_saved`, `kill_switch_cleared`, `run_ended`; `code` matches an alert's code, `agent` the row's agent, `procedure` a `run_ended`'s procedure |
| slack | each `message` event that an agent's app gets (`fleetd/slack.md`, "Event requests" step 5), but its own bot's and the subtypes "Addressed" drops, whatever its `addressed` | `agent` and `channel` match; `match` finds the text. Queued in the transaction that inserts `slack_seen`, so a Slack retry starts no second run. The agent's delivery does not change. |

#### Trigger URL

`POST https://<daffy.fleetVm>.exe.xyz:8001/proc/<name>`: the public
port of `fleetd/slack.md`, which answers this path too (an amendment
to its "Endpoints"). Whether this is how a caller outside exe.dev
should reach the hook is Q9 (`open.md`).

```
curl -fsS -X POST https://my-fleet.exe.xyz:8001/proc/ci-failure \
  -H "Authorization: Bearer $DAFFY_PROC_TOKEN" \
  -H "Content-Type: application/json" --data-binary @event.json
```

| answer | when |
|---|---|
| 202 `{run}` | queued |
| 401 `{"error":"unauthorized"}` | no token, a token that is not one of `<name>`'s, a revoked one, or no such procedure: one answer, so a stranger learns nothing |
| 404 | `trigger.url` is `false` in the latest version, or the procedure is disabled |
| 409 `{"error":"queue_full"}`, `"too_deep"` | as the codes above |
| 413 | a body over `daffy.fleet.proc.maxBody` |
| 422 `{"error":"body_not_utf8"}` | a body that is not UTF-8 |
| 429, `Retry-After` | more than `daffy.fleet.proc.urlRate` requests a minute for `<name>` |
| 503 `{"error":"kill_switch"}` | the kill switch is on |

- A token is `dfp_` and 43 base64url characters (32 random bytes).
  `daffy proc token add` prints it once; fleetd keeps only its sha256
  and its prefix. At most `daffy.fleet.proc.maxTokens` live per
  procedure. A comparison runs in constant time.
- fleetd reads no header but `Authorization` and `Content-Type`, and
  keeps no IP address. The body is the run's `input.body`.
- A refused request writes a `proc_url_refused {procedure, code}` row,
  at most one per name and code per `supervision.alert_quiet`, so a
  stranger cannot make `fleet.db` grow. A name with no procedure is
  recorded as `procedure: ""`, so unknown names share one row.
- The checks run in this order: rate (429), body size (413), token
  (401), `trigger.url` and `enabled` (404), UTF-8 (422), then the queue's
  refusals. The rate counts in fleetd's memory; a restart forgets it.
- fleet and slack triggers run in fleetd's follower: each second or less
  it reads the `fleet_events` rows after its cursor (`proc_follow`) and,
  in one transaction with the cursor, queues each match and writes each
  ended run's notify (below). A row is matched against the procedures as
  they are when the follower reads it. A `slack` `match` is a
  `regex-lite` pattern (Rust `regex` syntax without Unicode classes);
  one that does not compile is a save error.

#### Loops

A run's `depth` is 0, or the `depth` + 1 of the run that caused its
trigger: a `run_ended` row of a run, an `alert` about a run
(`proc_failed`), or `fleet.proc_run` through a run's `execute`. A
trigger past `daffy.fleet.proc.maxDepth` is refused `too_deep`. A
procedure's `trigger.fleet` that names its own `run_ended` is a save
error.

### Agent tools

The built-in backend `fleet` (`fleetd/fleet-tools.md`) gets procedure
tools. Each needs a grant as any tool. An agent never sets caps,
tokens, grants or `enabled`.

| tool | read_only | input | does |
|---|---|---|---|
| `fleet.proc_list` | 1 | `{}` | each procedure: name, latest version, enabled, triggers, last run |
| `fleet.proc_show` | 1 | `{name, version?}` | the text and meta of a version |
| `fleet.proc_runs` | 1 | `{name?, status?, limit?}` | runs, newest first |
| `fleet.proc_run_status` | 1 | `{run}` | status, error, result, cost and the journal's `n, kind, name, state, outcome` |
| `fleet.proc_run` | 0 | `{name, args?}` | queues a run; `{run}` (trigger `agent`) |
| `fleet.proc_cancel` | 0 | `{run}` | cancels a run this agent started |
| `fleet.proc_save` | 0 | `{name, text, comment?}` | adds the procedure or saves a new version (`saved_by = agent:<name>`) |
| `fleet.proc_revert` | 0 | `{name, version, comment?}` | as `daffy proc revert` |
| `fleet.proc_delete` | 0 | `{name}` | as `daffy proc rm` |

These are the first tools of `fleet` with `read_only = 0`: they amend
its invariants 1 and 2 and need the R3 security review (K12). A
procedure saved by an agent runs with the procedure's grants and caps,
which only the operator sets (K8), so a save cannot widen what any run
may do.

Built (daffy-046fd6, daffy-7b7780): the catalog and the parse are
`fleet::gateway::builtin`, the IO is
`crates/fleetd/src/features/gateway/fleet/procs.rs`. Each write is the
core function of its `daffy proc` command, so a save is checked alike
whoever makes it ("Save checks").

- **Caller.** A child counts as its root agent: `pm/lead` saves as
  `agent:pm`. A subsession and an `agent()` call are refused the write
  tools by the gateway (`writes`, check 8, K7).
- **`proc_run`.** The calling agent must be in `trigger.agents` of the
  latest version, else `tool_error` `<agent> is not in trigger.agents of
  procedure <name>`. The run's actor is `agent:<name>`, its input
  `{trigger: {kind: "agent", agent, at}, args}`. The other refusals are
  those of any trigger ("Triggers").
- **`proc_cancel`.** Only a run whose actor is the calling agent, else
  `tool_error` `run <id> was started by <actor>, not by <agent>`.
- **`proc_save`.** Adds the name when there is none or it is deleted,
  else saves the next version. An equal text saves nothing (`added:
  false`). Its answer and `proc_revert`'s are those of `daffy proc
  push --json`.
- **A run's script** (`execute` as `run-<id>`, with `proc:<name>`'s
  grants) may call the read tools and `proc_run`: the new run has actor
  `fleetd`, input agent `run-<id>` and the caller's depth + 1, so a chain
  ends at `maxDepth` ("Loops"); `trigger.agents` does not apply.
  `proc_cancel`, `proc_save`, `proc_revert` and `proc_delete` are
  `tool_error` for it: a script never edits a procedure.
- **Outputs.** As the `--json` of the command, in the form of
  `fleet-tools.md` (RFC 3339 times, `cost` in USD, no dashboard email).
  `proc_runs` rows have no `input` and no `result`; `proc_run_status` is
  `{run, journal}`, the run without `input` and each journal row as `{n,
  kind, name, state, outcome, error_code, error}`. `limit` is 20 with
  none, at most 200.

For the R3 review: an agent with `fleet.proc_save` can add itself to a
procedure's `trigger.agents`, and can change the script of a procedure
that already has grants. What bounds it is the procedure's grants and
caps (K8), the agent's own grant of `fleet.proc_save`, and the versions
(each save is a `procedure_saved` row by `agent:<name>`, and a revert is
one command).

### Notify

When a run ends, for each target in its version's `notify` under its
status:

- `operator`: a push through the `notify` integration, as an alert's
  (`fleetd/supervision.md`, "Alerts to the operator"): title `daffy
  proc <name>: <status>`, body `run <id>: <error, or the first 500
  characters of the result>. <dashboardUrl>/runs/<id>`. At most one per
  procedure and status per `supervision.alert_quiet`.
- `agent:<name>`: an `inbound` row, `kind = "procedure"`
  (`fleetd/chat.md`, "Inbound queue"), item `{run, procedure, status,
  error_code?, error?, result?}`, the result cut at
  `children.result_max` tokens of the agent (A22). The `procedure`
  family in `core/inbox.md` comes with daffy-8f2a87.

The operator push is a `fleet_events` row `proc_push` (no agent;
payload `{procedure, run, status, title, body}`), written in the
transaction that notifies the run's end. The alert pusher sends it as it
does an `alert` row (`fleetd/supervision.md`, "Alerts to the operator"):
in seq order, once, a failed push tried again with backoff, its time
stored in `alert_pushes` under `proc:<name>` and the status for
`alert_quiet`, so a restart neither loses nor repeats it (daffy-c785a4).
A push within `alert_quiet` gets its row and delivery `quiet`, no push.

A run that ends `failed` also writes an `alert` row `proc_failed` (no
agent; payload `{procedure, run, error_code}`), so the dashboard's
alerts show it whatever `notify` says. The alert pusher records it
without a push: the operator's push for a run is the `proc_push` that
`notify` asks for, so a failed run is at most one push.

The item's body is `procedure <name> run <id> <status>[: <code>:
<error>].` and, with a result, `Result: <result>`; its dedupe key is
`procedure:<run>:<ended_at ms>`. agentd reads the `procedure` family
through its inbound task, which runs for every agent with `--fleetd`,
whatever channels it enables (`agentd/channels/slack.md`, "Inbound").

### Alerts

| code | text |
|---|---|
| `proc_failed` | `procedure <name> run <id> failed: <error_code>: <error>. See <dashboardUrl>/runs/<id>.` |
| `proc_vm_orphan` | `fleetd removed VM <vm>, a procedure VM with no live pass. Check daffy proc runs and the exe.dev account for others.` |
| `exe_proc_down` | `fleetd cannot reach daffy-exe-proc: no procedure VM can be created or removed, and runs wait queued. Check the integration and its token on the fleet VM (exe.dev integrations).` |

### Commands (CLI on the fleet VM)

On fleetd's control socket, as `daffy def`. Output follows `cli.md`;
daffy-0cb119 adds these rows to `docs/cli.md` when it builds them.
Times print in UTC; a run prints as its number.

| command | does, prints | `--json` data |
|---|---|---|
| `daffy proc add <name> <file>` | adds the procedure with the file as v1 (a deleted name comes back, its next version); `v1 (sha256:<12hex>)` | `{procedure, version, sha256, saved_at, saved_by, comment, label, added}` |
| `daffy proc push <name> <file> [-m <comment>]` | the next version; its label. Equal text: nothing saved, said on stderr | as `add` |
| `daffy proc show <name> [--version <n>]` | the text | `{procedure, version, sha256, …, text, meta}` |
| `daffy proc log <name>` | `v<n>  <time>  <by>  <comment>` per version | `{procedure, versions, latest}` |
| `daffy proc diff <name> <a> <b>` | `meta: <changed fields or none>`, then a line diff | `{procedure, a, b, fields, diff}` |
| `daffy proc revert <name> <n> [-m <comment>]` | version n's text as the next version | as `push` |
| `daffy proc rm <name>` | deletes it; nothing | `{procedure}` |
| `daffy proc ls` | `<name>  v<n>  enabled\|disabled  <triggers>  <last status> <time>` per procedure | `{procedures}` |
| `daffy proc enable\|disable <name>` | nothing | `{procedure, enabled, changed}` |
| `daffy proc cap <name> [--daily <usd>\|off] [--models <m,...>\|any]` | sets the caps; with no flag prints them | `{procedure, daily_cost, models}` |
| `daffy proc token add <name>` | the new token, once | `{procedure, id, prefix, token}` |
| `daffy proc token ls <name>` | `<prefix>  <created>  <by>  [revoked <time>]` | `{procedure, tokens}` |
| `daffy proc token rm <name> <prefix>` | revokes it; nothing | `{procedure, prefix}` |
| `daffy proc run <name> [--args <json> \| --args-file <file>] [--wait]` | queues a run; its number. `--wait`: waits for its end, prints the result JSON, exits 1 with `run_failed` or `run_cancelled` and the error | `{run}`; `--wait`: `{run, status, result, error_code, error}` |
| `daffy proc runs [<name>] [--status <s>] [--limit <n>]` | `<id>  <name> v<n>  <trigger>  <status>  <queued>  <duration>  $<cost>`, newest first | `{runs}` |
| `daffy proc status <id>` | `name: value` lines, then one line per call: `<n>  <kind>  <name>  <state>  <outcome>  <duration>` | the run, its passes and its journal |
| `daffy proc logs <id> [--follow]` | the log lines: `<HH:MM:SS>  p<pass>  <line>` | `{lines}`; a stream with `--follow` |
| `daffy proc cancel <id> [--reason <text>]` | nothing | `{run, changed}` |
| `daffy proc resume <id>` | queues it again; nothing | `{run}` |
| `daffy proc fork <id> --at <n> [--version <v>]` | the new run's number | `{run, parent_run, fork_at}` |

A save that fails a check exits 5 with each error. A name, version or
run that does not exist exits 3. A second `add` of a live name, `rm` of
a procedure with a run not ended, `resume` of a run that is not
resumable, `cancel` of an ended run and `fork` of a run not ended exit
4. With fleetd down, exit 9.

### Dashboard

daffy-495273 builds the pages (`fleetd/dashboard.md`, "Procedures
(M10)"). What they show:

- `/procedures`: each procedure, as `daffy proc ls`, with its next
  scheduled fire and 24 h cost.
- `/procedures/<name>`: the versioned editor, as the definition editor
  (save, versions, diff, revert), the triggers, the caps, the tokens by
  prefix (names only: no token's text, operator only), Enable, Disable,
  Run.
- `/procedures/<name>/runs` and `/runs/<id>`: the live run page:
  status, passes and their VMs, the journal with each call's kind,
  name, state, outcome, duration and cost, the logs, the result;
  Cancel, Resume, and Fork on a journal row. Each agent call links to
  its log, and its log page to its Context, Model and Tools pages (M9),
  read-only from its replica.

## Functions

In `daffy-core` (pure) or `fleetd`.

- `procs::save(name, text, by, comment) -> Result<Version, Vec<Error>>`:
  "Save checks", then one transaction that inserts the row.
- `procs::queue(name, trigger, actor, input, depth) -> Result<RunId,
  Refused>`: "Triggers"; the version is the latest at that moment.
- `procs::schedule::due(now) -> Vec<Due>` (per entry: the run, the
  missed fires, the new `last_fire`): pure over the latest versions and
  `schedule_state`; `schedule::mark(due)` writes `last_fire` and
  `schedule_missed`.
- `procs::dispatch()`: starts passes for queued runs within the caps.
- `procs::watch()`: ends lost passes, timeouts and budget failures, and
  starts the next pass per `on_lost`.
- `procs::sweep()`: "Run VMs", "Sweep".
- `procs::fork(run, at, version) -> Result<RunId, Error>`.
- `procs::match_fleet(event, metas)`, `procs::match_slack(event, agent,
  metas)`: pure; which procedures an event starts.

## Invariants

1. Every VM fleetd creates through `daffy-exe-proc` has tag
   `daffy-proc` and a name `<fleetVm>-r<run>-pass<pass>` of a `run_passes`
   row that it inserted first. fleetd removes no other VM.
2. At most `daffy.fleet.proc.maxVms` passes are `starting` or
   `running`.
3. A run in a terminal status has no VM after the next sweep.
4. Only a run's current pass gets answers on the runner API: any other
   VM gets `stale_pass`. At most one pass of a run reports calls.
5. Procedure versions are 1, 2, ... with no gap; a version row never
   changes. A run's `version`, `input` and `seed` never change.
6. No trigger queues a run while the kill switch is on, or of a disabled
   or deleted procedure.
7. Once a run's cost reaches its `limits.cost`, no model call of it is
   forwarded.
8. A procedure's grants and caps change only by the operator (CLI or
   dashboard): no procedure text and no agent tool changes them.
9. The trigger URL queues a run only for a request with a live token of
   that procedure.
10. A journal entry's `Done` row never changes, and every call path
    with a model call has a replica.

## Failures

| Failure | Behavior |
|---|---|
| `daffy-exe-proc` down or refusing | Runs stay `queued`, or the pass ends `vm_failed` if its create failed. `exe_proc_down` once per outage, on the third call in a row that cannot reach it (a sweep's `ls` is tried three times first), and fleetd acks it on the first answer. Removal is retried by the sweep. |
| A VM that boots but whose runner never asks | `vm_failed` at `bootTimeout`; the next pass, up to `max_passes`. |
| A run VM dies or hangs | Lost pass ("Lost passes"). |
| fleetd restarts mid-run | Passes run on; their requests retry (O10). Heartbeat clocks start from fleetd's start, so no pass is lost by the restart. |
| fleetd answers a runner request with its own 5xx (a storage error) for 5 minutes in a row | The runner stops the pass; with no heartbeat it is lost at `lostAfter`, and `on_lost` decides, within `max_passes`. The error's hint names fleetd's log. |
| fleetd's DB is lost | Runs are lost with it; the sweep removes their VMs (none has a row). |
| A zombie VM of an old pass reports | 409 `stale_pass`; it stops. The sweep removes it. |
| The kill switch is set | Every run not ended is cancelled `kill_switch` and its VM removed. Triggers are refused until it is cleared. |
| An agent is deleted or renamed that a meta names | The next save fails its check; runs of older versions refuse that agent's `definition` as `bad_args` and skip a `notify` target that does not exist, with a `run_ended` note. |
| The proc image for fleetd's build is missing | `new` fails: `vm_failed`, and the error names the image. |
| A Slack or fleet event matches many procedures | Each queues its own run. |

## Tests

- Given `daffy proc add` and two pushes, then versions are 1-3, a revert
  of 1 is v4 with v1's text and `saved_by = revert`, and an equal push
  adds no row.
- Given a text whose meta `name` differs from the name, or with
  `limits.paralel`, then the save exits 5 and names the field.
- Given a run of a fake runner on a fake exe.dev: then fleetd creates
  one VM named `<fleetVm>-r1-pass1` with tag `daffy-proc`, answers its
  `GET /v1/proc/run`, records the journal, and on `end` removes the VM,
  sets `succeeded` and `result` (fleetd test).
- Given a pass whose heartbeats stop after call 2 is `Done` and call 3
  `Started`, then with `on_lost = resume` fleetd starts pass 2, answers
  calls 1-2 from the journal, and call 3 is `RunAgain` (agent) or
  `Resend` (execute); with `restart`, pass 2 has epoch 2 and an empty
  journal; with `fail`, the run fails `lost`.
- Given pass 1's VM still alive after pass 2 starts, then its requests
  get `stale_pass`.
- Given a finished run of 5 calls, when it is forked at 3, then the new
  run's journal has calls 1-2 copied `Done`, its runner runs only calls
  3-5, and `parent_run` and `fork_at` name the parent.
- Given a fork with a version whose call 2 differs, then it fails
  `journal_diverged` at call 2.
- Given `daffy.fleet.proc.maxVms = 1` and two runs, then the second
  stays `queued` until the first ends.
- Given a VM with tag `daffy-proc` and no live pass, then the sweep
  removes it and raises `proc_vm_orphan`; a VM with another tag or name
  is never removed.
- Given a sweep's `ls` failing twice and then answering, then no
  `exe_proc_down` alert is raised; given three calls in a row that cannot
  reach `daffy-exe-proc`, then one `exe_proc_down` alert, and the first
  answer after it acks it, while a later outage raises a new one.
- Given a run whose model spend reaches `limits.cost`, then the next
  model call is refused `run_budget`, the run fails `budget`, and its VM
  is removed; `daffy proc resume` after a push that raises the cost
  runs it on from the journal.
- Given caps `models = ["a"]` and an agent call with model `b`, then the
  call is `Done` `model_not_allowed` and no model request is forwarded.
- Given an agent call's codemode that calls a tool with `read_only = 0`,
  then the gateway answers `writes`; given the script's `execute` of
  the same tool, then it runs, with key `run-<id>/1/0/<n>`.
- Given a schedule `*/5 * * * *` and fleetd down for 20 minutes, then
  with `catch_up = false` no run starts for the missed fires and one
  `schedule_missed` row has `count = 4`; with `true`, one run starts.
- Given the trigger URL with a good token, then 202 and a run with
  `input.body` equal to the body bytes; with a bad token, a revoked one
  or an unknown name, then 401 with the same body, and at most one
  `proc_url_refused` row per `alert_quiet` for 100 such requests.
- Given `trigger.fleet = [{kind: "alert", code: "agent_down"}]`, when
  fleetd raises `agent_down`, then one run starts with the row as
  `input.event`.
- Given a procedure whose run fails and a second procedure triggered by
  `proc_failed` alerts of the first, then the chain stops at
  `maxDepth` with `too_deep`.
- Given `trigger.slack` for `pm` and `C1` with `match = "deploy"`, when
  Slack sends a message `deploy failed` in `C1` twice (a retry), then
  one run starts and `pm`'s delivery is as without the trigger.
- Given an agent with the grant `fleet.proc_run` that is not in
  `trigger.agents`, then the tool answers `tool_error` naming the field.
- Given the kill switch set during a run, then the run is `cancelled`
  `kill_switch`, its VM is removed, and a trigger answers `kill_switch`.
- Given a run that fails, then an `alert` row `proc_failed` exists, and
  a push is sent only when `notify.failed` has `operator`.
- NixOS VM test (daffy-858c3d): a fleet VM and a `proc` VM: the runner
  runs a procedure with an agent call (Replay model) and a step, the
  call's log is replicated, and the run ends `succeeded`.
- Kill harness (daffy-40e261, daffy-622214): the scripted run is a
  procedure, every other killed run with `on_lost = restart`; kills
  land in the runner, in an agent call's loop, and between a journal
  commit and its effect. The first pass of a run with `on_lost =
  restart` dies after a call of its epoch is in the journal, so every
  run of the harness restarts one whatever the seed picks (a kill
  before the first report leaves no call, and the run keeps its
  epoch). After each, the next pass gives the result of a run with no
  kill, no `Done` entry of any epoch changes, no `execute` key reaches
  the fake backend twice with one epoch, and no `Done` agent call has a
  second log (each epoch's logs are its own).
- **live** `proc-run` (`--write`): a two-call procedure runs on a new VM
  of daffy-fleet's account, ends `succeeded`, and `ls` shows no
  `daffy-proc` VM a sweep later.
- **live** `proc-resume` (`--destructive`): the test stops
  `daffy-proc.service` on a run's VM mid-run; the run resumes on a new
  VM and ends with the result of an unkilled run.
- **live** `proc-url` (`--write`): one curl with a token starts a run;
  one with a bad token gets 401.
- **live** `proc-sweep`: no VM with tag `daffy-proc` is left without a
  live pass (read as the run VMs `<fleetVm>-r<run>-pass<pass>` that `ls`
  lists, each checked against `daffy proc status`).
- **live** `proc-fork` (`--write`): a fork at call 2 of a finished run of
  three steps copies call 1, runs calls 2 and 3 and gives its parent's
  result.
- **live** `proc-budget` (`--write`): a run of two agent calls under a
  `limits.cost` the first one spends fails `budget`; a push that raises
  it and `daffy proc resume` end it `succeeded`, call 1 from the journal.
- The project's procedures (`procedures/*.js`: `nightly-review`,
  `ci-failure`, `alert-triage`) and the live tests' procedures
  (`xtask/src/live/procs/*.js`) parse and compile
  (`crates/core/tests/procedures.rs`).

## Config

No definition fields: an agent must not change how procedures run. The
meta fields are `core/procedure.md`'s. The fleet VM sets these.

### NixOS options

Options of the fleet role, in `nix/modules/daffy.nix`; each is the
fleetd flag of the same name (`daffy.fleet.proc.maxVms` is
`--proc-max-vms`). The fleet role also passes `daffy.fleetVm` as
`--fleet-vm` (default: the host name), the prefix of a run VM's name.
`registryAuth` is loaded as the credential `registry-auth`; a missing
file gives an empty one, read as a public image. fleetd refuses to
start when `lostAfter` is not over `heartbeat`, and a size or count of
0 is refused at parse.

| option | default | meaning |
|---|---|---|
| `daffy.fleet.proc.enable` | `false` | run procedures; off: triggers refuse `disabled` and no VM is made |
| `daffy.fleet.proc.exeProcUrl` | `https://daffy-exe-proc.int.exe.xyz` | the `daffy-exe-proc` integration |
| `daffy.fleet.proc.image` | `ghcr.io/<owner>/daffy-proc` | the image, without its tag; fleetd adds `:<sha12>` of its build |
| `daffy.fleet.proc.registryAuth` | none | the file with `<user>:<token>` for `--registry-auth`, through `LoadCredential` |
| `daffy.fleet.proc.sizes` | `{ default = { }; }` | the values `vm.size` may take, each `{cpu, memory, disk}` (each null or the `new` flag's value: `4`, `"8GB"`, `"40GB"`); `default` is always there, with no flags unless set. The flag `--proc-sizes` is `<name>[:cpu=<n>][:memory=<n>GB][:disk=<n>GB],...`; a name is `[a-z0-9-]+`, given once |
| `daffy.fleet.proc.maxVms` | `3` | passes in `starting` or `running` at once |
| `daffy.fleet.proc.bootTimeout` | `5m` | from `new` to the runner's first request |
| `daffy.fleet.proc.heartbeat` | `10s` | the runner's heartbeat |
| `daffy.fleet.proc.lostAfter` | `60s` | no heartbeat for this long: the pass is lost |
| `daffy.fleet.proc.sweepEvery` | `5m` | the VM sweep |
| `daffy.fleet.proc.maxTimeout` | `6h` | the largest `limits.timeout` |
| `daffy.fleet.proc.maxFile` | `256KB` | a procedure file |
| `daffy.fleet.proc.maxBody` | `256KB` | a trigger URL body |
| `daffy.fleet.proc.maxResult` | `64KB` | a run's result, a step's value, a journal result |
| `daffy.fleet.proc.maxTokens` | `5` | live tokens per procedure |
| `daffy.fleet.proc.urlRate` | `60` | trigger URL requests a minute per procedure |
| `daffy.fleet.proc.maxDepth` | `3` | runs in a chain of triggers ("Loops") |

## Not in scope

- The file, the script API and replay: `core/procedure.md`.
- Deleting old runs, logs and replicas: they stay, as replicas do.
- A procedure in a git repo as its source of truth: a copy can be
  pushed with `daffy proc push`.
- GitHub webhooks: a curl in the workflow reaches the trigger URL.
- Git in a run VM (a relay and a `github-<n>` integration per run).
- A standing runner VM, or one VM per call (pl-99c890, alternatives).
- Per-call VM sizes; a size per procedure is `vm.size`.
