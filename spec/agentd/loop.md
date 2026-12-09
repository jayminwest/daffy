# agentd/loop

## Purpose

The loop decides the next action of the agent from the log alone: run tool
calls, compact, deliver, call the model, or go idle. A restart therefore
continues at the same point with no saved loop state.

## Data

Terms: step boundary, turn, idle, open tool call and paused are in the
glossary (`README.md`).

### Pause

```rust
enum PauseBy { Operator, Fleetd, Agentd, Parent }   // Parent: M7

struct AgentPaused {          // event kind: agent_paused
    by: PauseBy,
    reason: String,
}

struct AgentResumed {         // event kind: agent_resumed
    by: PauseBy,
}
```

The agent is paused if the last `agent_paused` has no later
`agent_resumed`. The pause thus survives a restart.

Causes:

| by | cause |
|---|---|
| `Operator` | `daffy pause` (`agentd/channels/cli.md`) or the dashboard (M4) |
| `Fleetd` | a refusal: kill switch, budget, pause (`core/step.md`) |
| `Agentd` | a model step with an outcome other than `Ok` (upstream retries used up, a `Rejected` request, a `pre_step` hook block, poisoned), compaction failures, `limits.turn_steps` if set |
| `Parent` | in a subagent (M7): a pause of its parent, sent over the parent link (`core/children.md`, "Cascade") |

A pause by `Agentd` raises `paused`. Only the operator or fleetd resumes the
agent. A resume by fleetd after a `Fleetd` pause needs no operator. From
M3, a pause freezes background jobs, and a resume thaws them
(`core/step.md`).

From M7, a pause of an agent also freezes its subsession units and
pauses each subagent with by `Parent`. A resume thaws the units and
resumes each subagent whose last pause was by `Parent`, with
`agent_resumed{by: Parent}`; a subagent paused by any other cause stays
paused. A subagent paused by `Parent` freezes its own subsessions the same
way, so a pause of the agent reaches depth three (A13). A resume by
fleetd never clears a `Parent` pause: the parent's resume does.

### Turn steps

`turn_steps` is in the glossary (`README.md`). It is derived from the log.
`limits.turn_steps` is not set by default, as in Pi and Claude Code:
a durable agent can work for a long time in one turn. The guards for a model
that never ends its turn are the fleetd budget (M3) and a `pre_step` hook
on `turn_steps` (`core/hooks.md`). If the operator sets the limit, the loop
pauses the agent with by `Agentd` when a turn passes it.

## Functions

### `next() -> Action`

At each step boundary, before `next()`, the loop runs in this order:
`files::check()`, `inbox::fire_due(now)`, `log::check_disk()`.

`next()` is a pure function of the log, the clock and the definition.
Checks in this order. The first match is the action:

1. **Definition.** If a newer definition version exists: `LoadDefinition`.
   It appends `definition_loaded` and its `system` item in one transaction.
2. **Paused.** If paused: `Sleep`.
3. **Compaction in progress.** If a `compaction_started` has no end:
   `ContinueFork` (`core/compaction.md`, `resume`).
4. **Open tool calls.** If the last model step has open tool calls:
   `RunTools(calls)`.
5. **Compaction due.** If `compaction::should_compact()` gives a reason:
   `Compact(reason)`.
6. **Mid-turn.** If the last non-fork step is a tool step: `CallModel`.
   The tail ends in tool results that the model has not seen. Every
   pending and deferred item goes in this envelope. Also if the last
   non-fork step is a model step that did not end `Ok`: after the resume,
   the loop calls the model again (`core/step.md`, `run`).
7. **Wake.** If `inbox::should_wake()`: `CallModel`, with `deliver()` first.
   Deferred items go with the pending items.
8. **Idle.** Else `GoIdle`.

A `Compact` or `CallModel` on a context at `compaction.max_tokens` does
not start: `PauseFull` pauses by `Agentd` instead (`core/compaction.md`,
"Failure behavior"; a procedure call fails, `core/harness.md`).

### `GoIdle`

0. If `inbox::unsent_reply()` gives an alert, raise it: the turn answered
   a channel item with text and no `send` (`core/inbox.md`, "Unsent
   replies"). Its `system` item defers, so the agent stays idle.
1. Run the `on_idle` hooks (`core/hooks.md`). `continue` → its `system`
   item wakes the agent, and the loop goes back to `next()`.
2. If `compaction::should_compact()` at idle gives `Idle`: run it, then go
   back to `next()`. On a context at `compaction.max_tokens`: `PauseFull`.
3. Sleep until the first of: a new item, `inbox::next_fire()`, a resume, a
   new definition, a `daffy compact`, a background job end, a subsession
   unit end (M7).
4. Then a step boundary: the checks above, then `next()`.

While paused (`next()` step 2), the loop sleeps the same way. Timers still
fire, and items still arrive. They wait for the resume.

### `RunTools(calls)`

- `step::run_parallel(calls)`, at most `loop.max_parallel` at a time; a
  `write` or `edit` runs alone, in call order (`core/step.md`).
- Results are in call order. The loop waits for every call before the next
  model step.
- A call that asks for background starts its job and completes at once
  (`core/step.md`, "Backgrounded tools").
- Items that arrive during the calls wait for the next boundary.

### `CallModel`

- In one transaction: `inbox::deliver()` (if items are pending or
  deferred), then the model's `step_started`. A crash thus cannot leave a
  delivered envelope with no model step.
- Then `step::run` continues with the effect: `provider::call` with
  `context::build(head)`.
- A response with no `tool_use` ends the model's turn. The next `next()`
  goes idle, unless an item is pending.

### Stop

- On SIGTERM, the loop starts no new step. It waits for running steps up to
  `loop.stop_grace`, then appends `agentd_stopping{reason}` and exits.
  `on_stop` runs before the append.
- A step still running at exit is in flight. Recovery handles it. A stop
  thus uses the crash path, and a stop that is not clean loses nothing.
- Background jobs are systemd units and do not stop with agentd (M3).

### Writer

One task owns the DB connection and does every write. Channel adapters,
timers, the control socket and background watchers send their writes to
that task. `files::observe` and `files::check` run in that task. A step's
writes and a `receive` therefore never interleave in one transaction.
Readers (`follow`, `status`, `search`) use their own read-only
connections.

## Invariants

1. `next()` reads only the log, the clock and the definition. The loop
   keeps no state that a restart would lose.
2. The loop runs at most one model step at a time. A child runs its own
   loop on its own log, in its own process (`core/children.md`), so this
   holds per log: children add no concurrency to the loop.
3. Every open tool call gets a tool step before the next model step.
4. A model step after tool steps gets every item that is pending or
   deferred at its boundary, up to the envelope caps.
5. An agent with only deferred items does not wake.
6. While paused, no step starts, `deliver` does not run, and no fork
   compaction starts. `daffy compact --emergency` is the exception. `receive` and `fire_due` still run.
7. While a compaction runs, `deliver` does not run (`core/compaction.md`
   invariant 2).
8. A definition change takes effect at a step boundary, never inside a step.
9. If `limits.turn_steps` is set, a turn has at most that many steps.

## Failures

| Failure | Behavior |
|---|---|
| Crash after a model step with tool calls, before any tool step starts | The calls are open. `next()` gives `RunTools`. |
| Crash during parallel tool calls | Each in-flight call follows its own policy. The rest are open and run after recovery. |
| Crash while idle | Nothing is in flight. Startup runs `fire_due`, then `next()`. |
| Crash after `inbox_delivered` | It committed with the model's `step_started`, so the model step is in flight and reruns. |
| Model never ends its turn | No limit by default. The fleetd budget stops it (M3). If `limits.turn_steps` is set, the agent pauses at the limit and raises an alert. |
| Clock jumps forward while idle | `fire_due` fires every due timer once. Order is by `seq`. |
| Definition file is not valid | Keep the last valid definition. Raise an alert. |

## Tests

- Given a kill after a model step with 3 tool calls, when agentd restarts,
  then 3 tool steps run, and then one model step.
- Given 2 items that arrive during a tool step, then the next model step
  has both in one envelope.
- Given only a `system` item, then no model step runs. Given then a `cli`
  item, then one envelope holds both.
- Given a paused agent and a `cli` item, then no step runs. Given a
  resume, then the next model step gets the item.
- Given a pause by `Agentd`, when agentd restarts, then the agent is still
  paused.
- Given `limits.turn_steps = 50` and a scripted model that always calls
  `read`, then after 50 steps the agent is paused, and an alert exists.
- Given a timer due while agentd is idle, then the agent wakes at its fire
  time, with at most 1 s delay.
- Given a kill after the commit of `inbox_delivered`, when agentd restarts,
  then the model step reruns with the same envelope.
- Given a timer due during a long tool step, then the `timer` item is in
  the log at the next step boundary.
- Given a model step that ends with `Error`, then the agent is paused, and
  the log has `alert_raised{paused}`.
- Given a `dashboard` item and a model that ends its turn with text and no
  `send`, then the log has one `unsent_reply` alert, agentd's stderr has
  its line, and `next()` gives `GoIdle`. Given a restart, then the log
  still has one (daffy-9079).
- Given SIGTERM during a `bash` step that ends in 2 s, then the step
  completes, and the log ends with `agentd_stopping`.
- Given SIGTERM during a `bash` step longer than `loop.stop_grace`, then
  agentd exits, and recovery handles the step.
- Given a definition change during a tool step, then `definition_loaded`
  comes after that step's `step_completed`.
- Given 20 tool calls in one response and `loop.max_parallel = 8`, then at
  most 8 run at one time, and the results are in call order.
- Given a `bash`, a `write` and a `bash` in one response, then the first
  `bash` ends before the `write` starts, and the second starts after it
  ends: neither sees the write's temp file.
- Given any log, then `next()` gives the same action before and after a
  restart.
- Given a paused agent with a running subsession and a subagent, then the
  subsession's unit is frozen, and the subagent's log has
  `agent_paused{by: Parent}`. Given a resume, then the unit runs, and the
  subagent's log has `agent_resumed{by: Parent}`.
- Given a subagent paused by `Operator`, when its parent pauses and
  resumes, then it stays paused.

## Config

| field | default | meaning |
|---|---|---|
| `loop.max_parallel` | 8 | tool steps that run at one time |
| `loop.stop_grace` | `10s` | wait for running steps on SIGTERM |
| `limits.turn_steps` | not set | steps in one turn before a pause |

## Not in scope

- What happens at startup before the first `next()`: `agentd/startup.md`.
- How a step runs: `core/step.md`.
- Where a definition comes from: `agentd/startup.md` (M0-M2), then
  `fleetd/definitions.md` (M3).
- Kill: fleetd stops agentd and holds the agent (`fleetd/dashboard.md`,
  "Kill and start").
- Children: `core/children.md`. Each child is its own process with its
  own log and loop, so neither `RunTools` nor invariant 2 changes (A5).
