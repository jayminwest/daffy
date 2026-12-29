# core/step

## Purpose

A step is one model call or one tool call. It is the unit of durability: a
crash loses at most the steps in flight, and recovery decides what to do with
each one.

## Data

Steps are not a separate table. A step is a set of events in the log.

```rust
enum StepKind {
    Model,
    Tool { name: String, call: ToolCall },
}

struct ToolCall {
    model_step: Seq,           // the model step whose response holds the tool_use block
    tool_use_id: String,       // the id of that tool_use block
}

enum EffectPolicy {
    Rerun,   // safe to run again
    Verify,  // ask the world whether it happened, then decide
    Surface, // tell the model it was interrupted; never run again
}

struct StepStarted {           // event kind: step_started
    kind: StepKind,
    input: Payload,
    policy: EffectPolicy,
    attempt: u32,              // 1 on first run; +1 per rerun
}

enum Outcome {
    Ok,
    Error,        // the effect ran and failed
    Blocked,      // a hook or fleetd refused it; the effect did not run
    Revoked,      // the tool is not permitted; the effect did not run
    Interrupted,  // recovery could not tell whether the effect happened
    Poisoned,     // crashed agentd too many times; will not run again
}

struct StepCompleted {         // event kind: step_completed
    outcome: Outcome,
    output: Payload,           // tool step: ToolOutput. Model step: core/provider.md
    duration_ms: u64,
    verified: bool,            // true if the outcome came from a verify check
}

struct ToolOutput {
    text: String,              // the exact tool_result text the model sees (or a blob ref)
    is_error: bool,
    view: Option<FileView>,    // agentd/files.md
    blocked_by: Option<String>, // Blocked only: hook name, or "fleetd"
}
```

`ToolOutput.text` is rendered once, when the step completes, and stored.
Context never renders it again (`core/context.md`, rule 2). A change to an
outcome text in a later binary thus does not change old request bytes.

A tool step's `ToolCall` links it to its `tool_use` block. An open tool
call (glossary) is a `tool_use` block with no tool step that has its
`tool_use_id`.

Idempotency key for a step: `<agent>/<epoch>/<step_id>`. For a gateway
call inside a codemode script: `<agent>/<epoch>/<step_id>/<n>`, where `n`
is the call's position in the script. `epoch` is from the `agent` table
(`core/log.md`). A restore increments it, so a key never repeats after a
restore resets `seq`. See `fleetd/gateway.md`.

### Effect policy per tool

The tool definition declares the policy (`core/tools.md`, O9). The
definition cannot change it. Model calls are always `Rerun`.
`step_started` stores the policy, and recovery uses the stored policy, not
the policy of the current binary.

### Calls to fleetd

From M3, model calls and gateway calls go through fleetd. In M0-M2,
model calls go to OpenRouter, and the same classes apply. A failed call
falls into exactly one of five classes. The map from each error to its
class is in `core/provider.md`, "Errors".

| class | behavior |
|---|---|
| unreachable | The step stays in flight. agentd retries with backoff: 1 s, doubled each time, ceiling 60 s, no limit. After `limits.fleetd_wait`, agentd raises `fleetd_unreachable` once per outage. |
| upstream down | The provider is overloaded or failing (`decisions.md`, O26). The step stays in flight. agentd retries with the same backoff and no limit; a `retry-after` sets the next wait, up to the ceiling. After `limits.upstream_wait`, agentd raises `upstream_down` once per outage. No pause: the first `Ok` answer completes the step, and the agent goes on. |
| refused | No retry. The step completes as `Blocked` with fleetd's reason. agentd pauses the agent with by `Fleetd` until fleetd sends resume. |
| upstream fails | An answer that waiting does not fix: a response from an upstream other than the pin, a status that no other class names, or a call that ran past `provider.total_timeout` (`core/provider.md`, "Streaming"). Retry with the same backoff, at most `limits.model_retries` times. Then the step completes as `Error`, and agentd pauses the agent with by `Agentd`. For a total timeout, the error and the `paused` alert name `provider.total_timeout`, so the operator raises it or looks at the model's speed. |
| rejected | No retry. The step completes as `Error`, and agentd pauses the agent with by `Agentd`. A rejected request is a bug in agentd, a context that the provider refuses (`core/compaction.md`, "Emergency"), or a definition field that the model does not take: when the refusal names `thinking`, the `paused` alert points at the definition's `thinking` field, which is the provider's and depends on the model (`core/context.md`). |

An outage of a class runs from its first failed call to the next call
that ends in another way. So a call of another class ends it, and a
later failure starts a new outage with its own alert. Each wait is cut
by a random jitter of up to 20 %, so the agents of a fleet do not retry
in step. A wait ends early on the loop's pause and kill signals: an
operator pause or `daffy kill` stops the agent during an outage, and with
fleetd's kill switch on the next try is `Blocked`.

A retry is not a new attempt. It does not count toward `limits.poison`.
Retries are safe: model calls are `Rerun`, and gateway calls carry the
`<agent>/<epoch>/<step_id>/<n>` key. Inbox items keep arriving during a wait and wait for
delivery. The exact refusal response is in `fleetd/model-proxy.md`.

### A response cut at `max_tokens`

A response can stop at `max_tokens` before any tool call or final text,
especially when the model's reasoning counts against the output cap. The
step is `Ok`, and its `system` item (`core/inbox.md`, "System items") wakes
the agent when the response has no `tool_use` block, so the model goes on at
once. The second such cut in a row defers the turn and raises
`max_tokens_cuts` (`core/log.md`, "Alerts"): a model that always overruns
cannot loop, and the operator sees the cap. A cut that has a `tool_use`
block defers: its tool steps carry the turn.

## Functions

- `run(kind, input) -> StepCompleted`
  1. Append `step_started`. Commit.
  2. Run pre-step hooks. On a rerun, use the `hook_verdict` events already in
     the log for this step. Do not call those hooks again. A block verdict →
     append `step_completed{Blocked}` and return.
  3. `tools::permit` (`core/tools.md`). Not permitted → append
     `step_completed{Revoked}` with the permit error text and return. Then
     validate the input against the tool's schema. Invalid → append
     `step_completed{Error}` and return.
  4. Run the effect.
  5. Run post-step hooks.
  6. For a tool step, call `files::observe` (`agentd/files.md`).
  7. Append `step_completed`, with the events of step 6, in one
     transaction. Commit. A `codemode` step's open calls close first in
     that transaction, one `gateway_call_completed{unknown}` each, whatever
     its outcome: also when its effect could not read its journal to close
     them (`core/codemode.md`, invariant 5).

  A model step that completes with any outcome other than `Ok` pauses the
  agent with by `Agentd` (or by `Fleetd` for a refusal). The tail renders
  nothing for it (`core/context.md`). After a resume, the loop calls the
  model again.
- `run_parallel(calls) -> Vec<StepCompleted>`: one step per call, each with its
  own events. Returns the results in call order. The effects run at the same
  time, at most `loop.max_parallel` at once, except a tool that runs alone
  (`write`, `edit`): the calls before it end before it starts, and the calls
  after it start after it ends. Its temp file is in the tree, where another
  call (`bash`) would see it (daffy-d85223).
- `recover()`: called once at startup, before the loop runs. It uses the
  last logged definition (`agentd/startup.md`). For each in-flight step, in
  `seq` order:
  1. Its `attempt` is the number of attempts that ended in a crash. If
     `attempt >= limits.poison` → append `step_poisoned` and
     `step_completed{Poisoned}`, and raise `poisoned`. A poisoned model step
     also pauses the agent. Exception: a `Verify` step whose verify check
     says happened needs no run, so it is not poisoned → append
     `step_completed{Ok, verified: true}`. Its last attempt had the effect;
     a `Poisoned` outcome ("not run") would contradict the world.
  2. `Rerun` → `run` again with the same `step_id`, attempt + 1.
  3. `Verify` → call the tool's verify check with the idempotency key:
     - happened → append `step_completed{Ok, verified: true}`
     - did not happen → rerun as above
     - cannot tell → treat as `Surface`
  4. `Surface` → append `step_completed{Interrupted}`. The model sees when the
     step started, how long agentd was down, and that the outcome is unknown.

  A `codemode` step that completes here with no run (`Poisoned`,
  `Interrupted`) first closes each open call of its journal: one
  `gateway_call_completed{unknown}` per `gateway_call_started` with none,
  in the same transaction as its `step_completed` (`core/codemode.md`,
  invariant 5).

Poison limit: from the definition. Default 3.

### Backgrounded tools

From M3, on Linux only. In M0-M2 (the laptop has no systemd), no tool runs in
the background.

- The model asks for a tool call in the background. The step runs the effect
  "start the job", not the job itself.
- agentd starts the job as a transient systemd unit named
  `daffy-bg-<step_id>`, with `systemd-run` (with a tool user, through the
  root helper `daffy-bg-start@<step_id>.service`, `agentd/vm.md`). A wrapper writes the output and
  then the exit code to files in `<data>/bg/<step_id>/` (with a tool user,
  in root's `/var/lib/daffy-bg/<step_id>/`, `agentd/vm.md`).
- The job gets the environment of a foreground `bash` (agentd's, without
  `BASH_ENV`), but for the variables that systemd sets for each unit
  (`INVOCATION_ID`, `JOURNAL_STREAM`, `SYSTEMD_EXEC_PID`): the job's own.
  A variable that systemd cannot hold (a name that is not a shell name, a
  value that is not UTF-8 or has a control character other than a tab or
  a newline) is left out.
- The unit has `RuntimeMaxSec`, `MemoryMax` and `CPUQuota` from
  `tools.background.*`. A pause freezes every running job
  (systemd's `FreezeUnit`). A resume thaws them. A freeze or thaw that
  fails is tried again at the next poll. agentd's stderr gets a job's
  error lines only when they differ from the job's last poll, so a call
  that keeps failing the same way is one line.
- The step completes at once with `Ok` and the text `started in background
  as <step_id>`.
- The effect policy of the start step is always `Verify`, whatever the
  tool's own policy: the unit named
  `daffy-bg-<step_id>` exists, or its exit-code file exists → it happened. A
  unit name holds the `step_id`, so a rerun cannot start a second job.
- When the job ends, agentd calls `receive` with a `tool:<step_id>` item.
  The body is the output, capped as in `core/log.md`, "Blobs".
  Once the item is in the log, agentd removes the job's files (its job
  directory and its output directory). Not before: an exit-code file gone
  before the item is in the log would make the job look interrupted. A
  crash between the two leaves the files; the first poll after the next
  start removes the files of each job whose item is in the log.
  A start that fails removes the job's files at once, unless its unit
  runs: no item will come for that job. A crash before the removal leaves
  the step open, and its rerun starts the job again.
  A start step that completes with another outcome than `Ok` (poisoned,
  interrupted) has no job either: the first poll after the next start
  removes its files, unless its unit runs.
- At startup, after `recover()`, agentd checks each started job with no
  `tool:<step_id>` item:
  - exit-code file exists → `receive` the result.
  - unit still runs → watch it.
  - a failed unit and no exit-code file (a kill by `MemoryMax`, which
    leaves the wrapper no time to write one) → `receive` an item whose
    body says how, from systemd's record (`Result=`, `ExecMainCode=`,
    `ExecMainStatus=`): `killed: out of memory
    (tools.background.memory_max)` for `oom-kill`, else `ended with no
    exit code: systemd result <result>`, then `, signal <n>` or
    `, status <n>` when the main process ran. A job unit of the tool
    user is not collected when it fails, so systemd keeps that record
    until `daffy-bg-clean@` resets it with the job's files; in agentd's
    own manager (no tool user) no clean step runs, the unit is collected
    at once, and such a job is interrupted, as below. A failed unit
    counts as "its unit exists" for the start step's verify check.
  - no unit and no exit-code file → `receive` an item with the body
    `interrupted: outcome unknown`.

Updates use the crash path. Background jobs thus survive a deploy.

## Invariants

1. The `step_started` event commits before the effect starts.
2. A step has at most one `step_completed`.
3. A `Surface` step's effect runs at most once.
4. A poisoned step never runs again.
5. Every attempt of a step uses the same `step_id` and idempotency key.
6. When `recover()` returns, no step is in flight.
7. The model never sees a step result that is not in the log.
8. Every hook verdict that changes a step's result is in the log as
   `hook_verdict`, before that step's `step_completed`.
9. A `pre_step` hook runs at most once per step, and a rerun uses the
   logged verdict. A `post_step` hook runs at most once per attempt
   (`core/hooks.md`).

## Failures

| Failure | Behavior |
|---|---|
| Crash before `step_started` commits | No record. The tool call is open, and the loop runs it (`agentd/loop.md`). |
| Crash after `step_started`, before the effect | In flight. Recovery applies the policy. |
| Crash after the effect, before `step_completed` | In flight. Recovery applies the policy. Effect policies exist for this case. |
| Verify check itself fails | Treat as "cannot tell" → `Surface`. |
| fleetd unreachable, refuses, upstream down, or upstream fails | See "Calls to fleetd". |
| Backgrounded tool running at restart | It survives. See "Backgrounded tools". |

## Tests

- Given a `Surface` step, when the test kills agentd after the effect and restarts it,
  then the effect ran exactly once and the model sees `Interrupted`.
- Given a `Rerun` step, when the test kills agentd at any point and restarts it,
  then the step completes and has exactly one `step_completed`.
- Given a `Verify` step whose effect happened, when the test kills agentd before
  `step_completed` and restarts it, then the outcome is `Ok, verified: true` and
  the effect ran once.
- Given a step that crashes agentd every time and `limits.poison = 3`, then
  the step runs 3 times, then it is `Poisoned`, does not run again, and the
  log has `alert_raised{poisoned}`.
- Given a `Verify` step at the poison limit whose effect happened, when
  recovery runs, then it is `Ok, verified: true`, not `Poisoned`; when the
  effect did not happen, then it is `Poisoned`.
- Given a poisoned model step, then the agent is paused.
- Given a rejected model call whose refusal names `thinking`, then the
  `paused` alert points at the definition's `thinking` field.
- Given a poisoned `codemode` step with calls 2 and 3 started and not
  completed, then each gets `gateway_call_completed{unknown}` before the
  step's `step_poisoned` and `step_completed`.
- Given a `step_started` with policy `Surface` and a binary whose tool now
  declares `Rerun`, when recovery runs, then the outcome is `Interrupted`.
- Given a tool step, then its `step_started` has the `tool_use_id` and the
  model step of its call.
- Given a pre-step hook that blocks, then the effect does not run, the log has
  `hook_verdict` then `step_completed{Blocked}`.
- Given a `Rerun` step with a logged pre-step verdict, when recovery reruns
  it, then the hook is not called and the logged verdict applies.
- Given a tool removed from `tools.enabled` between two steps, when the
  model calls it, then the result is `Revoked` with the time of the change.
- Given three parallel tool calls, when the test kills agentd after one completes,
  then recovery handles the other two by their own policies.
- Given a background job, when the test kills agentd while the job runs and
  restarts agentd, then the job keeps on, and its result arrives as one
  `tool:<step_id>` item.
- Given a background start step that reruns after a kill, then one unit
  named `daffy-bg-<step_id>` exists.
- Given a background job that ends while agentd is down, when agentd starts,
  then the result arrives as one `tool:<step_id>` item.
- Given an `edit` step whose new text is present and old text absent, when
  recovery runs, then the outcome is `Ok, verified: true`, and the edit does
  not run again.
- Given an `edit` step where neither text is present, when recovery runs,
  then the outcome is `Interrupted`.
- Given fleetd down for 5 minutes during a model call, then the step
  completes after fleetd returns, with one `step_started` and attempt 1.
- Given fleetd down for longer than `limits.fleetd_wait`, then the log has
  one `alert_raised{fleetd_unreachable}` for the outage.
- Given the fleet kill switch on, when a model call starts, then the step is
  `Blocked`, there is no retry, and the agent is paused.
- Given 30 minutes of upstream 503, 502 and 529 responses and 200 streams
  with an `overloaded_error` event, then a 200, then the step completes
  `Ok` with one `step_started` and attempt 1, the agent is never paused,
  and the log has one `alert_raised{upstream_down}`.
- Given an upstream outage, then a connect failure, then upstream 503s
  again past `limits.upstream_wait`, then the log has two `upstream_down`
  alerts.
- Given a model call that always runs past `provider.total_timeout`, then
  the step is `Error` after `limits.model_retries` retries with one
  `step_started`, the agent is paused by `Agentd`, and the `paused` alert
  names `provider.total_timeout`.
- Given an upstream outage and an operator pause, then no try starts
  after the pause, and the step reruns at the resume.
- Given 6 responses in a row from an upstream other than the pin, then
  the step is `Error`, and the agent is paused after 5 retries.
- Given a background job and a pause, then the job's unit is frozen until
  the resume.
- Kill harness (M1, `milestones.md`): kill agentd at random points across a
  scripted run. After each restart, all invariants above hold.

## Config

| field | default | meaning |
|---|---|---|
| `limits.poison` | 3 | crash restarts of one step before it is poisoned (R6) |
| `limits.fleetd_wait` | `10m` | unreachable time before `fleetd_unreachable` |
| `limits.upstream_wait` | `5m` | upstream down time before `upstream_down` |
| `limits.model_retries` | 5 | retries of class upstream fails before pause |
| `tools.background.max_runtime` | `24h` | `RuntimeMaxSec` of a background job |
| `tools.background.memory_max` | `1GB` | `MemoryMax` of a background job |
| `tools.background.cpu_quota` | `100%` | `CPUQuota` of a background job |

## Not in scope

- Which tools exist and the permit check: `core/tools.md`.
- Hook protocol: `core/hooks.md`.
- Gateway call storage: `fleetd/gateway.md`.
- The agent loop that decides which step runs next: `agentd/loop.md`.
