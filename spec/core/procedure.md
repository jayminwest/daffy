# core/procedure

Status: approved by the operator on 2026-12-04 (daffy-b7aca2; decisions
K1-K14). Built by
daffy-c0919b (file parse), daffy-305601 (journal and replay) and
daffy-88b574 (the runner). Storage, runs, VMs, triggers and budgets are
in `fleetd/procedures.md`. The harness of each `agent()` call is the
procedure profile of `core/harness.md`.

## Purpose

A procedure is one JS file: a literal `meta` header that fleetd reads
without running code, then a script that mixes code with agent calls.
Every call the script makes is journaled, so a lost run resumes by
replay and a finished run can be forked from any call.

## Data

### The file

One UTF-8 file, at most `daffy.fleet.proc.maxFile` bytes
(`fleetd/procedures.md`, "Config"). An ES module with exactly two
exports:

```js
// nightly-review.js
export const meta = {
  name: "nightly-review",
  description: "Review yesterday's merged PRs and report to daffy-pm.",
  trigger: { schedule: [{ cron: "0 3 * * *", tz: "America/Los_Angeles" }] },
  limits: { timeout: "1h", cost: 2.0 },
  on_lost: "resume",
  notify: { failed: ["operator"], succeeded: ["agent:daffy-pm"] },
};

export default async function (input) {
  const prs = await execute("github.list_pull_requests", { owner: "o", repo: "r", state: "closed" });
  const merged = await step("merged", () => prs.filter((p) => p.merged_at));
  const review = await agent({
    prompt: "Review these PRs for risk:\n" + JSON.stringify(merged),
    model: "anthropic/claude-sonnet-5",
    tools: ["codemode", "search_tools"],
    context: { identity: "You review merged pull requests. Be brief." },
  });
  return { reviewed: merged.length, report: review.text };
}
```

- **Header.** The first statement, after comments and blank lines, is
  `export const meta = <literal>;`. Nothing else may come before it.
  The `;` may be left out when the literal ends its line, as JS allows.
- **Script.** The rest of the file. It has one `export default` of a
  function of one parameter, `input` (an `async` function, or one that
  returns a promise). Its resolved value is the run's result. It has no
  `import`: the sandbox has no modules.

### The meta literal

A JSON value, with these JS forms allowed and nothing else:

- keys as identifiers (`name:`) or quoted strings;
- strings in `"` or `'`, with the JSON escapes;
- trailing commas; `//` and `/* */` comments;
- numbers in JSON form.

Not allowed: identifiers as values, template strings, operators,
calls, spread, computed keys, functions, `undefined`, duplicate keys,
nesting deeper than 64.
`procedure::parse` reads it with a parser of its own in `daffy-core`
and never runs JS (K1). An error names the line and column:
`meta: 4:11: an identifier is not a value. meta must be a literal: no expressions, variables or template strings.`

### Meta fields

An unknown key is an error that lists the valid keys, with "did you
mean", as for definition fields (O12). Durations are strings in the
form of definition durations (`90s`, `10m`, `1h`). Money is a number of
USD.

| field | type | default | meaning |
|---|---|---|---|
| `name` | string, `[a-z0-9-]+`, at most 40 | required | the procedure's name; equal to the name it is saved under |
| `description` | string, one line | `""` | one line for lists and the dashboard |
| `trigger` | object | `{}` | the triggers besides manual ("Triggers") |
| `limits.timeout` | duration | `1h` | wall time of a run from its first pass's start; at most `daffy.fleet.proc.maxTimeout` |
| `limits.cost` | number | `1.0` | model spend of one run, every pass and call together |
| `limits.parallel` | int, 1-16 | `4` | calls in flight at once |
| `limits.max_calls` | int, 1-10000 | `200` | calls in one epoch of a run |
| `limits.concurrency` | int, 1-16 | `1` | runs of this procedure past `queued` at once |
| `limits.queue_max` | int, 0-100 | `10` | queued runs; a trigger beyond it is refused `queue_full` |
| `limits.max_passes` | int, 1-10 | `3` | passes of one run: the first, and each resume or restart |
| `vm.size` | string | `"default"` | one of `daffy.fleet.proc.sizes`: the `new` flags `--cpu`, `--memory`, `--disk` that size sets; `default` sets none unless the fleet gives it some |
| `on_lost` | `resume`, `restart` or `fail` | `resume` | what a lost pass does (`fleetd/procedures.md`, "Lost passes") |
| `notify` | object: status to targets | `{failed: ["operator"]}` | who hears of a run that ends `succeeded`, `failed` or `cancelled`; a target is `operator` or `agent:<name>` |

Meta limits only narrow. The operator's caps of a procedure (its daily
cost and its models) and the fleet's options are outside the file, so
a text that an agent saves cannot raise them (K8).

### Triggers

| key | value | a run starts when |
|---|---|---|
| `schedule` | list of `{cron, tz = "UTC", catch_up = false}` | the 5-field `cron` matches a minute in `tz` (an IANA name). Each field is `*` or numbers: `a`, `a-b`, lists and `/step`; no names, no `@daily` |
| `agents` | list of agent names | a listed agent calls `fleet.proc_run` and holds its grant |
| `url` | bool, default `false` | a POST with one of the procedure's tokens reaches its trigger URL |
| `fleet` | list of `{kind, code?, agent?, procedure?}` | fleetd appends a matching `fleet_events` row |
| `slack` | list of `{agent, channel, match?}` | a message in the Slack conversation `channel` (an id: `C…`, `G…` or `D…`) reaches `agent`'s app, and its text matches the regex `match` |

The operator can always start a run by hand (`daffy proc run`, the
dashboard). The checks of each trigger are in `fleetd/procedures.md`,
"Triggers".

### Input

The default export's parameter. Always an object with `trigger`:

| trigger | `input` |
|---|---|
| manual | `{trigger: {kind: "manual", by, at}, args}`; `args` is the JSON the operator gave, default `{}` |
| schedule | `{trigger: {kind: "schedule", cron, at}}`; `at` is the fire time, not the start time |
| agent | `{trigger: {kind: "agent", agent, at}, args}` |
| url | `{trigger: {kind: "url", at, content_type}, body}`; `body` is the raw request body, as a string |
| fleet | `{trigger: {kind: "fleet", at}, event: {seq, ts, kind, actor, agent, payload}}` |
| slack | `{trigger: {kind: "slack", agent, at}, event}`; `event` is Slack's event object as fleetd got it |
| fork | the parent run's `input`, unchanged |

Times are UTC RFC 3339. `input` is stored with the run and is the same
on every pass.

### Script environment

The script runs in the codemode runtime (`core/codemode.md`, "Script
environment", "Process"): QuickJS in a child process, as the tool user.
Globals:

| global | meaning |
|---|---|
| `agent(opts)` | one agent call in the procedure profile: a promise of an `AgentResult` |
| `step(name, fn)` | one code step: runs `fn()` and journals its value; a promise of that value |
| `execute(tool, args)` | one gateway call as the procedure: a promise of the result, as in codemode |
| `ProcError` | `{code, message, n}`: what a call rejects with |
| `console.log`, `console.error` | a line in the run's logs |

Nothing else: no `fetch`, no file system, no timers, no modules. The
script is a function of `input`, the run's seed and the journal (K2):

- `Date.now()` and `new Date()` give the run clock: the run's
  `started_at` until call 1 is answered, then the `ended_at` of the last
  answered call. The clock moves only when the script gets an answer,
  and a replay gives the logged times. The child runs with `TZ=UTC`.
- `Math.random()` is a PRNG seeded from the first 8 bytes of the sha256
  of the run's `seed`. A fork keeps its parent's seed.
- Each call gets the next `n` (1, 2, ...) when the script makes it.
  Answers reach the script in `n` order: the answer to call `n` waits
  until calls `1..n-1` are answered. A `Promise.all` of calls sees the
  same order on every pass.
- At most `limits.parallel` agent and execute calls are in flight at
  once. The others wait, in `n` order.

### `agent(opts)`

| opt | type | default | meaning |
|---|---|---|---|
| `prompt` | string | required | the call's one inbox item |
| `definition` | string, an agent name | none | start from that agent's latest saved definition |
| `model` | string | the base definition's | the call's `model`; required with no `definition` |
| `reasoning` | `"low"`, `"medium"`, `"high"` or `"max"` | the base definition's | the call's `reasoning` (`core/context.md`) |
| `context` | `{identity?, js?}` | the base's | the identity text, and the source of the context function (`core/context.md`, "Context function") |
| `tools` | list of tool names | the base's `tools.enabled` | the call's `tools.enabled` |
| `harness` | object of tables | `{}` | the definition tables `loop`, `limits`, `compaction`, `hooks`, `plugins` and `provider`, as JSON; each key it sets replaces the base's |
| `label` | string, at most 80 | `agent` | the call's name in the journal and on the dashboard |

- **Call definition.** `procedure::call_definition(base, opts, path)`
  builds one definition text: the base (the named agent's text, or an
  empty one), with `name` set to the call's path ("Call path") and each
  given opt set over it. The text is part of the call's `args`, so the
  journal's `args_hash` covers it. `definition::parse` checks it, then
  the procedure profile: a `cmd` hook is refused (`core/harness.md`,
  "Failures"), and each tool the profile lacks is removed and named in
  `args.removed`. A text that fails is the call's `bad_args` answer,
  with every `FieldError`.
- **Upstream.** The call runs on one pinned upstream (R9, A25). A
  `model` over a base, with no `harness.provider`, gets the base's
  upstream for that model: its `children.upstreams` entry, else its
  `provider.upstream`, as a child of that agent would. With no base
  there is nothing to inherit: the call needs `model` and
  `harness.provider.upstream`, and one without is `bad_args` naming
  `model` or `harness.provider.upstream` (daffy-67c589). A
  `harness.provider` replaces the base's whole table, so it gives its
  own `upstream` too. Its `base_url` is never the definition's: a run
  VM holds no provider key, so the call's model requests go to fleetd's
  `/v1` (the runner's `--fleetd`).
- **Run.** The call runs the loop of `agentd/loop.md` in the procedure
  profile, on its own log, in its own process, with its own empty
  `tools.workdir` that is removed when the call ends (K4). The prompt
  is the log's first item, written with the log, as a subsession's
  task is (`core/children.md`). The call ends at its first `GoIdle`.
- **Reads only.** The call's `codemode` may call only tools with
  `read_only` (K7): a lost call runs again whole, with new keys, so a
  write could run twice. The script makes every write with `execute`,
  whose key is stable.
- **Result.** `AgentResult` is `{text, steps, cost, log}`: the text of
  the last model step, the number of steps, the call's model spend in
  USD as a decimal string, and the log's path.
- **Compaction.** `Threshold` only (`core/harness.md`, "Profiles"):
  the operator's `daffy compact` and `Idle` never run in a call, and its
  definition never changes, so `ModelSwitch` cannot. A compaction or a
  model step that would start on a context at `compaction.max_tokens`
  does not: the fork would have no room, and nothing else makes room in
  a call. The call pauses by `Agentd` with the reason `the context has
  <n> tokens, at compaction.max_tokens (<max>); …` and fails
  (daffy-67c589).
- **Failure.** A call that pauses (by `Agentd`: `limits.turn_steps`,
  a model error, `compaction.max_tokens`) rejects with
  `ProcError{call_failed}` and the pause's reason. A model call that
  fleetd refuses for a budget ends the run (`fleetd/procedures.md`,
  "Budgets").

### `step(name, fn)`

- `name`: a string of at most 80 characters. `fn` takes no argument and
  may return a promise.
- `fn` runs after call `n`'s journal entry commits. Its value must be
  JSON (not `undefined`, no function, no cycle), at most
  `daffy.fleet.proc.maxResult` bytes as JSON. Else the step's outcome
  is an error, `bad_value`.
- `fn` may not call `agent`, `step` or `execute`: such a call rejects
  with `ProcError{nested_call}` and gets no journal entry.
- A `fn` that throws gives an error outcome: the step rejects with
  `ProcError{step_error}` and the thrown message. The error is
  journaled: a replay rejects the same way and does not run `fn`.
- A step is a named checkpoint: the run page shows it, and a replay or
  a fork skips its work.

### `execute(tool, args)`

One gateway call (`fleetd/gateway.md`, "Call") as the procedure, with
the procedure's grants (`proc:<name>`, K8). Unlike a call inside an
`agent()`, it may write. Its idempotency key is
`run-<id>/<epoch>/0/<n>`: the same on every pass of one epoch of a run,
so a resend after a lost pass is answered from the gateway's record.
Its answer is that of codemode's `execute`: an outcome other than `ok`
rejects with `ProcError`, the outcome as `code` and codemode's text
(`core/codemode.md`, "Call results").

### Call path

Each execution of an `agent()` call has its own log, named by the path
`run-<id>/c<n>-<k>`: run `id`, call `n`, and `k` = 1 for its first
execution, + 1 for each later one. From epoch 2 (`on_lost = restart`,
`fleetd/procedures.md`, "Lost passes") the call's part starts with the
epoch: `run-<id>/e<epoch>-c<n>-<k>`, so a restart's call `n` never
reuses the name of an earlier epoch's log, which stays. Epoch 1 has no
epoch part, so each execution has exactly one path. A fork is a new run
with paths of its own. The path is its `x-daffy-agent`, its replica's
name and its definition's `name`; fleetd takes it only in the run's
current epoch. Each part is `[a-z0-9-]+` (`core/children.md`,
"Attribution").

### The journal

fleetd keeps it (`fleetd/procedures.md`, table `run_calls`) and is its
only writer (K3). One entry per call of the run's current epoch:

```rust
struct Entry {
    n: u32,                    // 1, 2, ... in the order the script made the calls
    kind: CallKind,            // Agent | Step | Execute
    name: String,              // the agent call's label, the step's name, the tool
    args: Json,                // agent: {definition, prompt, removed}; step: {}; execute: the args
    args_hash: Hash,           // sha256 of the canonical JSON of [kind, name, args]
    pass: u32,                 // the pass that last started it; 0 for a fork's copy
    tries: u32,                // agent: logs made (the k of the last); else 1
    started_at: Ts,
    done: Option<Done>,        // None: Started
    copied_from: Option<RunId>,// a fork's copy of its parent's entry
}

struct Done {
    outcome: Outcome,          // Ok | Error { code, message }
    result: Option<Json>,      // AgentResult, the step's value, the tool's result; an error's detail
    ended_at: Ts,
}
```

`args_hash` uses the canonical JSON of codemode's `args_hash`. A
`Started` entry has no outcome and a `Done` one always has one, by
construction. The types, `decide` and `fork` are in
`daffy_core::procedure::journal`; the tables and the writes that apply a
decision are `procedure::runs` (`report`, `complete`, `copy_fork`).

### The replay decision

`procedure::decide(logged: Option<&Entry>, now: &Call, max_calls: u32) -> Decision`:
pure, in `daffy-core`. `logged` is the journal's entry `n` of the current
epoch, `max_calls` the version's `limits.max_calls`. fleetd runs it for each call that the runner
reports (`fleetd/procedures.md`, "Runner API"):

| journal entry `n` | decision |
|---|---|
| none, `n` within `limits.max_calls` | `Run`: append the entry `Started`, then run the call |
| none, `n` over `limits.max_calls` | `TooMany`: the run fails `too_many_calls` |
| another `kind`, `name` or `args_hash` | `Diverged{logged, now}`: the run fails `journal_diverged` |
| `Done` | `Answer`: its outcome and result. Nothing runs |
| `Started`, `Agent` | `RunAgain`: a new log, `k` + 1, from the prompt. The old log stays |
| `Started`, `Execute` | `Resend`: the same key; the gateway answers from its record |
| `Started`, `Step` | `RunAgain`: `fn` runs again |

The divergence text: `the script took another path on replay at call <n>: logged <kind> <name>, now <kind> <name>`,
with `with other args` at the end when only `args_hash` differs, then
`. To run the new path, fork the run at call <n>: daffy proc fork <id> --at <n>.`

### Logs

A `console` line is `{pass, after, stream, line}`: `after` is the number
of calls answered when it was written. While a pass replays (before its
first call that the journal does not answer), its lines are not sent:
an earlier pass sent them. Exactly: the runner holds the lines written
since the last answer; a journal answer or a `RunAgain`/`Resend` drops
them (the pass that reported that call sent them), a `Run` or the
script's end sends them. A line is cut at 4 KB.

### The runner

`agentd proc` on the run's VM (daffy-88b574). A thin loop around the
child and fleetd:

1. `GET /v1/proc/run`: the script, `input`, seed, clock, limits and the
   journal of the current epoch.
2. Start the child with the script. The line protocol is codemode's,
   with `call.kind` (`agent`, `step`, `execute`), a `step_done {n,
   outcome, value}` line for a step's value, and `ended_at` in each
   `result` line for the clock.
3. For each call: report it to fleetd and act on the decision. For
   `Run` and `RunAgain` of an agent call: make its data directory and
   log, start its loop, replicate its log as any log
   (`agentd/replication.md`), and report its result at `GoIdle`. Report
   each outcome before the answer goes to the child.
4. Heartbeat every `daffy.fleet.proc.heartbeat`. Stop at once (kill the
   child and every call's process) when fleetd answers `stale_pass` or
   `run_ended`. The runner starts each call's process in a process
   group of its own and kills each running group at the pass's end, so
   the stop does not rest on the unit's cgroup; a call it killed is no
   crash and is not reported again. Calls still running when the script
   ends (never awaited) are killed too (daffy-67c589).
5. On `done`: report the result or the error, then exit 0.

Wire details (daffy-88b574; types in `daffy_core::procedure::wire`):

- An agent call's `args` are its `opts` as given (`name` is the
  label); fleetd parses them with `procedure::Opts::from_json`.
- The child's `done` error carries its class as a prefix:
  `script_invalid: `, `bad_result: ` or `script_error: ` (none:
  `script_error`). The runner reports `{error: {code, message}}`; a
  child that ends with no `done` line is `{lost}`.
- The child's runtime string (`heartbeat.runtime`) is
  `rquickjs-0.15.0/sandbox-3/procedure-1`.
- An agent call runs in `agentd proc-call --data <dir>` with `call.json`
  (`{run, n, tries, definition, prompt}`) under `--root`
  (`/var/lib/daffy-proc`): a subsession's loop (`Options::subsession`)
  that ends at its first `GoIdle` with `result.json`. Its first item is
  the prompt, source `parent`, sender `run-<id>`. Its `work/` is its
  `tools.workdir`, removed at its end. Once its process has ended
  (result or crash, not a stop), the runner pushes the tail of its log
  that fleetd lacks (`core/children.md`, "Log after the end") before it
  reports the call's end, while its pass is live; a failed push is a
  stderr line and fails nothing.
- An `execute` is `POST /v1/tools/call` with `x-daffy-agent: run-<id>`,
  `x-daffy-step: 0`, `x-daffy-attempt: 1`, `x-daffy-call: <n>`. A
  refusal is the call's error `refused`; a 409 `stale_pass` stops the
  pass.
- Requests that do not reach fleetd, or get a 5xx, are sent again (1 s,
  doubled, at most 60 s apart). Not reaching fleetd, or a 5xx from the
  integration in front of it, is fleetd restarting: no bound. A 5xx in
  fleetd's own `{error, code, hint}` (a storage error, say) is sent
  again for at most 5 minutes in a row; then the runner stops the pass
  as at a `stale_pass`, and once its heartbeats stop fleetd loses the
  pass and `on_lost` decides (`fleetd/procedures.md`, "Lost passes").

The runner keeps no state of its own: the journal and the call logs in
fleetd are the run's state, and the VM's disk is never part of it (K4).

## Functions

- `procedure::parse(text) -> Result<Procedure, Vec<MetaError>>`: the
  header and the meta fields. Runs no JS. `Procedure` holds `meta` with
  its defaults, the byte offset where the script starts, and where each
  given field's value starts (`pos(field)`), so a check made after the
  parse (fleetd's "Save checks") names a line and column too. A
  `MetaError` prints as `meta.<field>: <line>:<col>: <problem>. Valid:
  <valid>.`; the field is left out for the header as a whole. A
  `trigger.fleet` entry of kind `run_ended` that names the procedure
  itself is an error of `parse` (`fleetd/procedures.md`, "Loops").
- `procedure::check_script(text) -> Result<(), MetaError>`: compile the
  whole file as an ES module in the sandbox's engine and check that it
  has a default export. Runs nothing: not a top-level statement, not a
  function (the form of `plugin::check`, `core/harness.md`). The
  default export is found by linking a probe module that imports
  `default` from the file and then a name an empty module never
  exports, so linking always fails before any body runs. The error has
  field `script` and prints as `script: <line>:<col>: <problem>.`,
  the line and column in the file; an `import` fails here too (the
  sandbox has no modules). Whether the default export is a function of
  one parameter is not checked: that needs the script to run.
- `procedure::call_definition(base, opts, path) -> Result<(String,
  Vec<String>), Vec<FieldError>>`: the call's definition text, and the
  tools the profile removed.
- `procedure::decide(logged, now, max_calls) -> Decision`: "The replay
  decision".
- `procedure::fork(journal, at, parent) -> Result<Vec<Entry>, ForkError>`:
  entries `1..at-1`, each `Done`, with `copied_from = parent` and `pass`
  0. A `Started` entry before `at` is an error (`conflict`): a finished
  run has none. `at` outside 1 to the last call + 1 is `invalid`; a
  journal with a gap in `n` is `corrupt`.
- `procedure::runs::report(tx, run, epoch, pass, call, max_calls) ->
  Decision`: `decide` on entry `n`, with the write it needs in fleetd's
  transaction: `Run` appends the entry `Started` (a new call that is
  not the journal's next is `conflict`), `RunAgain` records the pass,
  `tries` and `started_at`, `Resend` the pass.
  `procedure::runs::complete(tx, run, epoch, n, outcome, result) -> Ts`:
  the entry `Done` at the transaction's time (the script's clock); an
  entry that is not `Started` is `conflict` and does not change.
- `procedure::next_fire(cron, tz, after) -> Option<Ts>`: the next fire
  time; `None` when the cron never matches (`0 0 31 2 *`). When both day
  fields are restricted (neither starts with `*`) a day matches either, as
  in Vixie cron. A time that a DST change skips fires at the same offset
  after it; a repeated one fires once.

## Invariants

1. `parse` never runs JS: a header with an expression is an error, not a
   value.
2. A journal entry commits `Started` before its call has an effect:
   before an agent call's log exists, before the gateway gets an
   execute, before a step's `fn` runs.
3. A `Done` entry never runs again and never changes. An `execute` key
   is sent with one `args_hash` only.
4. Within one epoch of a run, call numbers are 1, 2, ... with no gap,
   and the answers reach the script in `n` order.
5. The same script, `input`, seed and journal give the same calls in the
   same order, the same `Date.now()` and `Math.random()` values, and the
   same result.
6. An `agent()` call never makes a gateway call to a tool that writes.
7. Each execution of a call has a log of its own; no two share one.
8. No call reads a file that another call wrote: each call's
   `tools.workdir` is new and is removed at its end.

## Failures

| Failure | Behavior |
|---|---|
| A header that is not a literal, no `meta`, an unknown or bad field | `parse` fails with every error, each with its field, line, column and the valid values. No version is saved. |
| A script that does not compile, imports a module, or has no default export | `check_script` fails: `script: <line>:<col>: <error>.`, and fleetd refuses the save ("Save checks" 3). A version saved before that check whose script does not load fails its run `script_invalid`. |
| The script throws, or its promise rejects | The run fails `script_error`, with the message and the line. |
| The script returns a value that is not JSON or is over `maxResult` | The run fails `bad_result`. |
| A replay takes another path | The run fails `journal_diverged` ("The replay decision"). |
| More than `limits.max_calls` calls | The run fails `too_many_calls`: `the script made more than <max> calls. Raise limits.max_calls or split the work.` |
| An agent call's definition is not valid | The call is `Done` with `Error{bad_args}` and every field: the script gets `ProcError{bad_args}` and may go on. |
| An agent call's process crashes while its pass lives | The runner runs it again (`RunAgain`) once. A second crash: `ProcError{call_failed}`, `call <n> crashed twice: <exit>. Its logs: <paths>.` |
| The child crashes or writes a bad line | The pass ends. fleetd treats it as lost (`fleetd/procedures.md`, "Lost passes"). |
| A replay on a binary with another `runtime` | It replays (K13). Each pass records its `runtime`; a new one that changes the path is `journal_diverged`. |

## Tests

- Given a header with `name: N` (an identifier), a template string, a
  call or `1 + 1`, then `parse` fails and names the line and column, and
  no JS ran (no runtime in the test).
- Given `limits.paralel`, then the error names `limits.parallel`.
- Given meta `name` `a` saved as `b`, then the save fails and names both.
- Given each row of "The replay decision", then `decide` gives that
  decision (unit tests).
- Given a script of 3 calls (agent, step, execute) run against a fake
  fleetd, when its pass is killed after call 2 is `Done` and call 3 is
  `Started`, then the next pass answers calls 1-2 from the journal, runs
  no `fn` and no agent loop for them, resends call 3 with the same key,
  and the result equals that of a run with no kill.
- Given a pass that fleetd stops while an agent call runs, then the
  call's process group is dead, the call is not reported again, and no
  call starts after the stop.
- Given an agent call whose context passes `compact_at`, then it
  compacts (`Threshold`); given one at `compaction.max_tokens`, then it
  fails with the reason and does not compact; given `daffy compact`,
  then it does not compact.
- Given `agent({prompt, model, context})` with no `definition` and no
  `harness.provider.upstream`, then the call is `bad_args` naming
  `harness.provider.upstream`; given a `model` the base pins in
  `children.upstreams`, then the call runs on that upstream.
- Given a script that reads `Date.now()` and `Math.random()` between
  calls, then a replay gives the same values, and a fork at call 2 gives
  the same values before call 2.
- Given `Promise.all` of 3 agent calls whose results arrive in reverse
  order, then the script sees them in `n` order on every pass.
- Given a journal whose call 2 is `execute("a", …)` and a replay whose
  call 2 is `execute("b", …)`, then the run fails `journal_diverged`, and
  the text names both and the fork command.
- Given a step whose `fn` calls `agent`, then that call rejects
  `nested_call` and has no journal entry.
- Given an agent call with `tools: ["send", "set_timer", "codemode"]`,
  then its tools array has only `codemode`, and `args.removed` names the
  other two.
- Given an agent call with a `cmd` hook in `harness.hooks`, then it is
  `bad_args` with the text of `core/harness.md`, "Failures".
- Given an agent call whose codemode calls a tool with `read_only = 0`,
  then the gateway answers `writes` and the backend has no call.
- Given two agent calls where call 1 writes a file in its workdir, then
  call 2 cannot read it.

## Config

No definition fields. The meta fields are in "Meta fields"; fleetd's
options are in `fleetd/procedures.md`, "Config". The harness of each
`agent()` call takes the definition fields of `agentd/definition.md`.

## Not in scope

- Storage, versions, runs, VMs, triggers, budgets, the CLI and the
  dashboard: `fleetd/procedures.md`.
- Timers, sleeps or waits for an outside event inside a script: a run
  that must wait is two runs, the second started by a trigger.
- Files that outlive a call: results leave as values (agent text, step
  values) or through `execute`. A shared volume or a git worktree per
  run is later work.
- Code steps with effects (a shell on the VM). A step is pure JS; an
  effect is an `execute` or a tool of an agent call.
- Writes from inside an `agent()` call (K7).
- A procedure that calls another, other than through a trigger.
