# fleetd/model-proxy

## Purpose

The only path from an agent to a model (O1). fleetd checks each request
against the agent's own log and definition, enforces the kill switch and
budgets, forwards the bytes unchanged, and records each call's tokens and
cost (R9, O24).

## Data

### Path

```
agentd ──peer integration `fleetd`──▶ fleetd :8000 /v1/messages
fleetd ──`llm` integration──▶ https://llm.int.exe.xyz/openrouter/v1/messages ──▶ OpenRouter
```

- agentd's `provider.base_url` is `https://fleetd.int.exe.xyz/v1`. agentd
  sends no `Authorization` header from M3: the VM holds no key
  (`agentd/vm.md`). The edge adds the peer key and sets
  `X-Exedev-Source-Vm`.
- fleetd sends no key either. The `llm` integration holds the OpenRouter
  key and is attached only to the fleet VM.
- Checked live (2026-10-26): through the `llm` integration,
  `/openrouter/v1/messages` honors `provider.order` with
  `allow_fallbacks: false`, streams SSE, and returns cache token counts.
- One port, 8000, for the agent API (`/v1/…`) and the dashboard (M4). A
  request with `X-Exedev-Source-Vm` is an agent. A request without it is
  a person, known by `X-Exedev-Userid` (`fleetd/auth.md`). `/v1/…`
  refuses a request with no `X-Exedev-Source-Vm`.
- Checked live (2026-10-26): the exe.dev web proxy removes an
  `X-Exedev-Source-Vm` that the client sends, and the peer path replaces
  it with the real source VM. Neither path lets a caller forge it. A peer
  request also carries the VM owner's `X-Exedev-Userid`, so the user
  header does not tell an agent from a person.

### Request

agentd sends the body of `core/provider.md`, "Request body", with one more
header:

| header | value |
|---|---|
| `x-daffy-step` | the `step_id` of the model or fork step |
| `x-daffy-attempt` | the `attempt` of that step's current `step_started` (1, then +1 per rerun) |
| `x-daffy-agent` | the caller's path (M7, A10): `<agent>`, `<agent>/<name>`, `<agent>/sub-<step_id>` or `<agent>/<name>/sub-<step_id>` (`core/children.md`, "Attribution"). Absent: the VM's agent. |

`x-daffy-agent` says which log a call belongs to: the caller's replica
(`agentd/replication.md`). It records who made a call; it does not prove
it. The edge vouches for the VM only, and every child shares the VM
(A10, A11). No check below treats it as a credential: a wrong path can
only name another log of the same VM, whose own checks then apply.

### Checks

fleetd runs these in order, before any byte goes upstream. The first that
fails decides the response.

1. **Caller.** `X-Exedev-Source-Vm` names an agent in `agents`
   (`fleetd/definitions.md`). No header → 401. Unknown name → 404.
   `x-daffy-agent` names that agent or a descendant of it: its first part
   is the VM's agent, each part is `[a-z0-9-]+`, it has at most three
   parts, and only the last can be `sub-<step_id>`. Else refuse
   `wrong_agent`. The checks below use the caller's path; "the agent" in
   them is the caller. A run's VM (caller `Run`, `fleetd/auth.md`) sends
   the path of a started agent call of its current epoch instead
   (`run-<id>/c<n>-<k>`; `run-<id>/e<epoch>-c<n>-<k>` from epoch 2): a pass that is
   not the run's live one gets 409 `stale_pass`, an ended run
   `run_ended`, any other path `wrong_agent`. A run has no hold (check
   3); check 5 adds its procedure's caps' `models`
   (`model_not_allowed`), and check 6 is the run's `run_budget`,
   `proc_budget` and `fleet_budget`, never an agent's `budget`; each
   budget refusal ends the run (`fleetd/procedures.md`, "Model proxy and
   gateway", "Budgets").
2. **Kill switch.** The fleet-wide kill switch is off. On → refuse
   `kill_switch`.
3. **Agent hold.** The operator has not stopped this agent, or any
   ancestor of it, in fleetd (`fleetd/supervision.md`). Stopped → refuse
   `agent_stopped`. A hold of an agent thus refuses every call of its
   descendants (A13).
4. **Logged step.** fleetd waits until the agent's `replicated_seq` is at
   least `x-daffy-step`, for at most `proxy.replica_wait`. Then the replica
   has a `step_started` for that `step_id`, of kind model, with no
   `step_completed`, and with `request_hash` = sha256 of the body bytes.
   - Wait timed out → 503 with no `x-daffy-upstream`. agentd treats it as
     unreachable and retries (`core/step.md`).
   - The step is open and the replica has the `step_started` of
     `x-daffy-attempt`, with another hash → refuse `not_logged`: agentd
     logged other bytes for that attempt.
   - The step is open, but the replica has no `step_started` of
     `x-daffy-attempt` yet → wait for it in the same
     `proxy.replica_wait`, then 503 as above. A rerun after a restart
     (attempt + 1) can have other bytes than attempt 1: recovery builds it
     with the last logged definition, or with the definition file when that
     one no longer builds (`agentd/startup.md`, step 9).
   - Without `x-daffy-attempt` (an agentd from before it), any attempt with
     this hash passes, and an open step with only other hashes waits, then
     503: fleetd cannot tell a rerun on its way from a body agentd did not
     log.
   - No model step with that `step_id`, or the step is completed → refuse
     `not_logged`.
5. **Definition.** From the replica, the definition in effect at that
   `step_started` (the last `definition_loaded` before it). A
   subsession's log has its own: the parent's definition at its start,
   with the spawn's `model` and the parent's upstream for that model
   (`core/children.md`, "Tools", A25):
   - `model` in the body is that definition's `model`, or the model of
     the definition in effect at the head's `compaction_completed`. The
     second case is the fork of a model-switch compaction, which runs on
     the old model (R17). Else refuse `model`.
   - `provider.order` in the body is `[provider.upstream]` and
     `allow_fallbacks` is `false`. For the fork on the old model, the pin
     is the old model's upstream: the head prefix's `upstream`, else that
     definition's pin for the model. Else refuse `upstream`.
   - `max_tokens` in the body is at most that definition's `max_tokens`.
     Else refuse `max_tokens`.
6. **Budget.** The agent's cost in the last 24 h is under
   `limits.daily_cost`. Else refuse `budget`. From M7 this holds for the
   caller and for each ancestor with a `limits.daily_cost`: a child's
   spend is taken from its parent's budget, not added to it (A9). The
   fleet's cost in the last 24 h is under the fleet budget. Else refuse
   `fleet_budget`.

Check 4 means that no model call happens without a `step_started` in the
agent's log, and the log reaches fleetd before the call does. A request
that agentd did not log cannot pass, with any credential.

fleetd parses the body as JSON only to read the fields above. It forwards
the original bytes.

### Refusal

```
HTTP 403
x-daffy-refused: 1
content-type: application/json

{"type":"error","error":{"type":"daffy_refused","code":"<code>","message":"<text>"}}
```

`code` is one of `wrong_agent`, `kill_switch`, `agent_stopped`, `run_ended`,
`not_logged`, `model`, `upstream`, `max_tokens`, `model_not_allowed`,
`budget`, `fleet_budget`, `run_budget`, `proc_budget` (the last three
and `model_not_allowed` for a procedure run only). `message` names the value that failed
and the fix (O12). Examples:

- `model: request has anthropic/claude-sonnet-5, definition v4 has anthropic/claude-opus-5.5. agentd and fleetd disagree: report this as a bug.`
- `budget: agent pm spent $5.03 in the last 24 h. limits.daily_cost is $5.00. Raise it with daffy def push, then daffy resume. limits.budget_resume = "operator".`
- `wrong_agent: x-daffy-agent is qa/sub-12, but this VM's agent is pm. A child's path starts with its VM's agent. Report this as a bug.`

agentd maps any response with `x-daffy-refused: 1` to `Refused`
(`core/provider.md`). The step completes `Blocked`, and agentd pauses the
agent with by `Fleetd` (`core/step.md`). The operator resumes it, except
in "Budgets".

### Budgets

| budget | where | default |
|---|---|---|
| per agent | `limits.daily_cost` in the definition | none |
| fleet | `daffy fleet budget <usd>` / `daffy fleet budget --off`, a row in fleetd's DB | none |

- Both are rolling 24 h sums of `cost_micros`. The fleet budget sums
  every agent.
- Roll-up (M7, A10): an agent's sum holds its own rows and the rows of
  every descendant: `agent` = `<path>` or starts with `<path>/`. A
  subagent's `limits.daily_cost` is at most its parent's ("Subset"), and
  its parent's budget counts its calls too. A refusal names the budget
  that refused, which can be an ancestor's.
- A change to the fleet budget is in fleetd's own log
  (`fleetd/supervision.md`), with the operator and the old and new value.
- Both refusals raise an operator alert in fleetd about the caller's
  path: the `alert` row's `agent` is `pm`, `pm/verifier` or
  `pm/verifier/sub-7` (daffy-8771), so a child's refusal is shown and
  pushed as an agent's is. A `budget` refusal by an ancestor's cap is
  the exception: its alert row's `agent` is that ancestor, since the cap
  is the ancestor's, so one cap that refuses many descendants is one
  alert (`fleetd/supervision.md`, "Alerts to the operator";
  daffy-aaf7d5).
- After a `budget` or `fleet_budget` refusal, `limits.budget_resume`
  decides: that of the definition whose `limits.daily_cost` refused (the
  caller's or an ancestor's), or the caller's for `fleet_budget`.
  - `operator` (default): the caller stays paused until the operator
    resumes it.
  - `auto`: fleetd resumes the caller's path when the refused budget has
    room: at the time that the oldest calls leave the 24 h window and the
    sum drops under the cap. fleetd sends the resume
    (`fleetd/supervision.md`), and the caller's log has
    `agent_resumed{by: Fleetd}`. A budget raised by the operator also
    makes room.
- Any other refusal code always waits for the operator.

#### Budget waits (daffy-8771)

A wait is keyed by the caller's path, the VM's agent or a child, and
names the budget that refused, so a child that hits its own
`limits.daily_cost` waits and resumes on its own, as an agent does:

```sql
CREATE TABLE budget_waits (          -- an `auto` refusal, until room
  agent      TEXT PRIMARY KEY,       -- the caller's path
  code       TEXT NOT NULL,          -- `budget` or `fleet_budget`
  refused_at INTEGER NOT NULL,
  budget     TEXT                    -- the path whose limits.daily_cost refused;
                                     -- NULL: the fleet budget (migration 2;
                                     -- a `budget` row from before it: its agent's own)
);
```

- The cap is the one in effect when fleetd looks: the latest saved
  `limits.daily_cost` of `budget` (a subagent's is its saved definition,
  `fleetd/definitions.md`), or the fleet budget. A cap turned off is
  room.
- A forwarded call of the path ends its wait: it has room.
- A wait with room queues one `resume` for its path. The `resume` of a
  subagent goes to the subagent's own command long-poll
  (`fleetd/supervision.md`, "Commands to agentd"), not to its parent.
- While the operator holds the path or an ancestor (check 3), fleetd
  queues no budget resume: the wait stays, and its resume comes after
  the release, so a budget resume never undoes the pause of a hold.
- While the path or an ancestor is paused, fleetd queues no budget
  resume either (daffy-15f2b1): a pause is not fleetd's to undo, and a
  subagent woken while its parent is paused runs with no parent. The
  pause is the replica's projection, the one behind the `paused` status
  (`fleetd/supervision.md`, "Agent status"): the last `agent_paused` of
  that path with no later `agent_resumed`, read from its replica in
  fleetd's data directory. A path with no replica, or with one fleetd
  cannot read, has no known pause and resumes as before; a pause the
  replica has not replicated yet is the same. agentd's `resume` clears
  only a pause by `Fleetd` (`fleetd/supervision.md`, "Commands to
  agentd"), so an operator's pause still holds.
- A subsession has no command long-poll and fleetd never resumes it: its
  refusal raises the alert and leaves no wait, and its message says that
  its parent ends it (`end_child`) and spawns it again.

### Forwarding

- Method, path and body bytes unchanged. fleetd passes `content-type`,
  `anthropic-version`, `anthropic-beta` and `x-openrouter-metadata`, and
  drops every other request header, `x-daffy-step`, `x-daffy-attempt` and
  `x-daffy-agent` included.
- The response streams back as it arrives, unbuffered. fleetd reads a copy
  of the stream for `usage`, `model`, the message `id` and the served
  upstream.
- An error status from upstream passes through with the header
  `x-daffy-upstream: 1` added (`core/provider.md`, "Errors"). A failure to
  reach the `llm` integration is 502 with `x-daffy-upstream: 1`: the
  upstream path failed, not fleetd.
- fleetd does not retry. agentd owns retries (`core/step.md`).
- fleetd sets no timeout shorter than agentd's `provider.total_timeout`.

### Calls table

```sql
CREATE TABLE model_calls (
  id            INTEGER PRIMARY KEY,
  agent         TEXT NOT NULL,         -- the caller's path (x-daffy-agent, M7)
  step_id       INTEGER NOT NULL,
  started_at    INTEGER NOT NULL,      -- ms
  duration_ms   INTEGER,
  model         TEXT NOT NULL,
  pinned        TEXT,                  -- the body's provider.order[0], the upstream it pins
  request_hash  TEXT NOT NULL,
  bytes         INTEGER NOT NULL,
  status        INTEGER,               -- HTTP status to agentd; NULL if the stream broke
  refused       TEXT,                  -- refusal code, or NULL
  upstream      TEXT,                  -- served provider, from the response
  upstream_error TEXT,                 -- type of a stream `error` event (overloaded_error), or NULL
  message_id    TEXT,
  input_tokens  INTEGER,
  output_tokens INTEGER,
  cache_read    INTEGER,
  cache_write   INTEGER,
  cost_micros   INTEGER                -- USD × 10^6, from usage.cost
);
CREATE INDEX model_calls_agent_time ON model_calls(agent, started_at);
```

- A row is inserted when the checks finish, and updated once when the
  stream ends. Refusals have a row.
- The budget sums `cost_micros` of the agent's rows with `started_at` in
  the last 24 h. A call whose stream broke counts with the cost OpenRouter
  reported, or 0 if none.
- A call in flight (inserted, not yet updated) counts a fixed reservation
  (`IN_FLIGHT`, $0.10) until its update writes the cost (daffy-088544).
  The budget checks and the insert are one write transaction, so of
  calls checked at once each sees the others: a budget with room for one
  call lets one through. The row is updated when the stream ends or
  breaks, when agentd goes away (also before the upstream answers), and
  by the start-up recovery after a crash, which counts it at 0.
- The dashboard reads this table for cost, tokens and cache hit rate (M4).
- `daffy fleet status`, the `fleet.status` and `fleet.children` tools and
  the dashboard's Children table read a path's most recent `upstream` from
  here: the upstream that served the last row that reported one
  (daffy-3792a0). `daffy log` instead prints the upstream a model response
  reported in its own `step_completed` (`core/provider.md`, "Events").

### Provider down (daffy-9df7da)

O26's other half. agentd already retries a down provider with no limit
(`core/step.md`), so fleetd keeps the fleet's own view of the outage and
tells the operator once, not once per agent:

```sql
CREATE TABLE provider_down (        -- one row per upstream whose calls fail
  upstream    TEXT PRIMARY KEY,     -- the pinned upstream
  since       INTEGER NOT NULL,     -- the first failed call's started_at
  alert_seq   INTEGER,              -- its provider_down alert, once raised
  last_status INTEGER,              -- the newest failure's status
  last_error  TEXT                  -- and its upstream_error
);
```

- A forwarded call's row records the upstream the body pinned (`pinned`,
  check 5). A call that ends in the upstream-down class (a status of 429,
  500, 502-504 or 529, or a stream `error` event) opens the outage of that
  upstream, or refreshes its last error. A call whose stream broke (no
  status) changes nothing: it says nothing about the upstream.
- The first failed call's `started_at` is the outage's `since`. The next
  call pinned to that upstream that answers ends it: any status other
  than the upstream-down class is an answer, so a 400 also says the
  upstream is up.
- When the outage is `supervision.provider_down_after` old (default `2m`,
  `daffy.fleet.providerDownAfter`), fleetd raises one `provider_down`
  alert about the fleet (no agent): `upstream <u> has failed since <time>
  for <n> agents (<names>). Last error: <status> <upstream_error>. The
  agents wait and go on by themselves.` The row keeps the alert's seq, so
  a later look and a fleetd restart raise nothing again.
- The answering call acks that alert, by `fleetd`, with the note
  `answered again at <time> after <duration>`, and clears the row. A
  later failure is a new outage and raises a fresh alert.
- `provider_down::outages(db)` is the read the dashboard's waiting view
  takes (`fleetd/dashboard.md`, "Agent status"): per upstream, its
  `since`, its alert seq, the agents whose calls failed in it and its last
  error. `provider_down::is_down(db, upstream)` answers for one upstream,
  and `provider_down::waiting(db, agent)` is one agent's wait on a down
  upstream: the pinned upstream, the outage's `since` and its tries
  (`fleetd/supervision.md`, "Agent status").

### Kill switch

One row in fleetd's DB: `kill_switch(on, set_at, set_by, reason)`.
`daffy fleet kill --reason <text>` sets it, `daffy fleet unkill` clears
it. Each change is logged in fleetd's own log (`fleetd/supervision.md`).
The gateway (M5) reads the same switch.

## Functions

- `check(caller, path, step_id, body) -> Result<Checked, Refusal>`:
  checks 1-6. `path` is `x-daffy-agent`.
  Pure, except for the replica and table reads that it takes as input.
- `forward(checked, body) -> Stream`: send upstream, tee the stream to
  `record`.
- `record(call, usage)`: the `model_calls` row.
- `spent(path, now) -> Micros`: cost in the last 24 h of `path` and its
  descendants.

## Invariants

1. The body that reaches the `llm` integration is byte-identical to the
   body that agentd sent.
2. Every forwarded call has a `step_started` in the agent's replica with
   the same `request_hash`, and that event's `seq` is at most
   `replicated_seq` when the call starts.
3. No call is forwarded while the kill switch is on.
4. Every request that reaches check 2 has exactly one `model_calls` row.
5. Every refusal has `x-daffy-refused: 1`, a code from the list, and a
   message that names the fix.
6. No request header from agentd other than the four in "Forwarding"
   reaches upstream.
7. fleetd holds no model key.
8. A call is forwarded only if `x-daffy-agent` names the VM's agent or a
   descendant of it, and no ancestor of the caller is held
   (`core/children.md`, invariants 8 and 9).
9. One `provider_down` alert per upstream outage, and none before the
   outage is `supervision.provider_down_after` old.

## Failures

| Failure | Behavior |
|---|---|
| fleetd down | agentd gets a connect failure or a 502/503 from the edge with no `x-daffy-upstream`: unreachable. The step waits and retries. |
| Replication behind or broken | Check 4 waits, then 503: unreachable. agentd raises `fleetd_unreachable` after `limits.fleetd_wait`. fleetd alerts on lag (`fleetd/supervision.md`). |
| OpenRouter or the `llm` integration fails | Status passes through with `x-daffy-upstream: 1`: upstream down. agentd waits with no limit and does not pause (O26). fleetd records `upstream_error` when the stream carries an `error` event, and raises `provider_down` (`fleetd/supervision.md`). |
| fleetd crashes mid-stream | agentd sees a broken stream: `Transport`. The step reruns. The `model_calls` row has no `duration_ms`. On start, fleetd closes such rows with `status` NULL. |
| A served upstream other than the pin | Forwarded as is. agentd rejects it (O23). fleetd records `upstream`, so the dashboard shows it. |
| Budget reached mid-turn | The next model call is refused. The agent pauses. Steps already in flight finish. |
| A stolen peer key used from outside the VM | Not possible: the key never leaves the exe.dev edge. A request from another VM names that VM, and check 4 fails for it. |

## Tests

- Given a model step, when agentd calls through fleetd to a recording
  upstream, then the recorded body is byte-identical to agentd's body,
  and its sha256 is the step's `request_hash` (M3 test 12).
- Given a live call through fleetd, then `model_calls` has the cache
  tokens, and a second call with the same prefix has `cache_read > 0`
  (M3 test 12, **live**).
- Given the kill switch on, when an agent starts a model call, then fleetd
  answers 403 `kill_switch`, the step is `Blocked`, and the agent is
  paused (M3 test 11).
- Given a request whose `model` differs from the definition in effect,
  then fleetd refuses `model`, and nothing reaches upstream (M3 test 17).
- Given a body whose sha256 is not the `request_hash` of the attempt that
  `x-daffy-attempt` names, on an open step, then fleetd refuses
  `not_logged` at once, and nothing reaches upstream. Without
  `x-daffy-attempt`, then after `proxy.replica_wait` fleetd answers 503
  with no `x-daffy-upstream`. Given an `x-daffy-step` that is no model
  step in the replica, then fleetd refuses `not_logged`.
- Given a rerun whose bytes differ from attempt 1's and only attempt 1 is
  replicated, then fleetd answers 503 (not `not_logged`), and the retry
  proceeds once the replica has attempt 2.
- Given a request with an `x-daffy-step` beyond `replicated_seq`, when the
  replica catches up within `proxy.replica_wait`, then the call proceeds.
  When it does not, then the answer is 503 with no `x-daffy-upstream`.
- Given a model step that agentd reruns after a crash (same `step_id`,
  attempt + 1) and calls before its new `step_started` reaches fleetd,
  then fleetd answers 503 with no `x-daffy-upstream`, agentd retries it as
  unreachable, and the retry proceeds once the replica has the step.
- Given a model switch from version 3 to 4, then the fork step with the
  old model passes check 5, and the next model step with the new model
  passes.
- Given an agent whose calls in the last 24 h cost more than
  `limits.daily_cost`, then the next call is refused `budget`, and the
  message names the amount, the limit and the fix.
- Given two agents whose sum in the last 24 h is over the fleet budget,
  then the next call of either is refused `fleet_budget`.
- Given `limits.budget_resume = "auto"` and a `budget` refusal, when the
  fake clock moves past the time that the sum drops under the cap, then
  fleetd resumes the agent, and its next model call succeeds.
- Given `limits.budget_resume = "operator"` and a `budget` refusal, when
  the sum drops under the cap, then the agent stays paused.
- Given a subagent `pm/verifier` with its own `limits.daily_cost` and
  `limits.budget_resume = "auto"` and a `budget` refusal of its call,
  then the `alert` row's agent is `pm/verifier`, the wait is
  `pm/verifier`'s, and once its sum drops under its cap fleetd queues
  one `resume` for `pm/verifier` and none for `pm` (daffy-8771).
- Given a subagent refused by its parent's `limits.daily_cost`, then its
  wait has room when the parent's sum drops under the parent's cap.
- Given a held parent and a waiting subagent with room, then no resume
  until the release.
- Given a subsession's `budget` refusal with `budget_resume = "auto"`,
  then an alert under its path, no wait, and a message that names
  `end_child`.
- Given a `budget_waits` row from before migration 2 (no `budget`), then
  its room is its agent's own budget.
- Given upstream answers 529, then agentd gets 529 with
  `x-daffy-upstream: 1`.
- Given a call pinned to `anthropic` that answers 529, then `provider_down`
  holds `anthropic`; after `supervision.provider_down_after`, fleetd raises
  one fleet `provider_down` alert naming the upstream, the waiting agents
  and the last error, and a second look raises nothing.
- Given two agents whose calls to one upstream fail, then one alert names
  both agents, not one alert each.
- Given a second upstream whose calls fail, then it has its own outage and
  its own alert.
- Given the upstream answers again, then the outage clears and its alert
  is acked `answered again at <time> after <duration>`; a later failure
  raises a fresh alert.
- Given a call whose stream broke, then no outage opens or ends.
- Given agentd sends `authorization` and `x-daffy-step`, then neither
  reaches upstream.
- Given a request with no `X-Exedev-Source-Vm`, then 401, and no
  `model_calls` row.
- Given a request through the exe.dev web proxy with a forged
  `X-Exedev-Source-Vm`, then fleetd does not see the header, and `/v1/…`
  answers 401 (**live**).
- Given a request whose `x-daffy-agent` names an agent of another VM, then
  fleetd answers 403 `wrong_agent`, and nothing reaches upstream (M7
  done-when 6).
- Given a subsession's calls, then `model_calls.agent` holds its path,
  and its parent's 24 h sum includes them. Given a parent over its
  `limits.daily_cost`, then its children's calls are refused `budget`
  (M7 done-when 6).
- Given a held agent, then a call from its subagent or its subsession is
  refused `agent_stopped` (M7 done-when 7).
- Given a forked subsession's first call, then `model_calls` records
  cache reads for it (M7 done-when 2; **live** `child-fork-cache`).

## Config

| field | default | meaning |
|---|---|---|
| `limits.daily_cost` | none: no budget | USD per rolling 24 h of model calls, as a string, for example `"5"` or `"12.50"` |
| `limits.budget_resume` | `"operator"` | after a budget refusal: `"operator"` waits for the operator, `"auto"` resumes when the budget has room |

fleetd's own settings are NixOS options of the fleet role
(`fleetd/supervision.md`): the upstream URL
(`https://llm.int.exe.xyz/openrouter/v1/messages`), the port (8000), and
`proxy.replica_wait` (`5s`). The fleet budget is runtime state, not an
option.

## Not in scope

- Token-count and batch APIs.
- A direct OpenRouter key in fleetd (O1, "Later"). Only the upstream URL
  changes.
- Per-agent rate limits. The budget is the only limit in the MVP.
- Gateway calls: `fleetd/gateway.md` (M5).
