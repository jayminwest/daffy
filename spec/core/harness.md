# core/harness

Status: approved by the operator on 2026-12-04 (daffy-96c58b; decisions
H1-H10). The JS context plug
point (daffy-117816) and the procedures spec (daffy-b7aca2) are built
from this file. Built: the plug-in runtime and the JS hooks of the
durable profile (daffy-8670eb); the procedure profile waits for its
runner (daffy-88b574).

## Purpose

The harness is agentd's loop as one agent's settings and plug-in code
configure it. It has two profiles, durable and procedure, specified
apart, and one plug-in runtime that both share (H1, H2).

## Data

### What the harness is

The harness of an agent is three things, and nothing else (H1):

1. **The loop.** agentd's own code: `agentd/loop.md`, `core/step.md`,
   `core/compaction.md`, `core/inbox.md`, `core/context.md`. A
   definition cannot replace it. There is no swappable harness: no other
   agent CLI runs in the VM in its place.
2. **Settings.** The definition fields that tune the loop: `loop.*`,
   `limits.*`, `compaction.*`, `hooks.*`, `context.*`, `plugins.*`.
   Which definition field belongs to which primitive (context, model,
   trigger, tools, harness) is the field map of daffy-ea4da4; this file
   only names the fields it adds.
3. **Plug-ins.** JS functions given in the definition that run at fixed
   plug points:
   - a JS hook at a gate hook point (`core/hooks.md`, "JS hooks");
   - the context function, which renders the system blocks of a prefix
     (`core/context.md`, "Context function").

The harness also has a **profile**: durable or procedure. The runner
picks it; no definition field sets it (H2).

### Profiles

| | durable | procedure |
|---|---|---|
| runs | `agentd`: an agent, a subagent; `agentd subsession`: a subsession | one `agent()` call of a procedure run (`core/procedure.md`) |
| lives | until its parent, the operator or fleetd ends it | from its prompt to its first `GoIdle` |
| recovery | `recover()` per step policy (`core/step.md`): it resumes mid-turn. A subsession is never resumed (`core/children.md`, A5) | none. A lost call runs again whole, from its prompt, with a new log |
| log | its own `agent.db`, replicated to fleetd | its own `agent.db`, replicated to fleetd as `run-<id>/c<n>-<k>` (`run-<id>/e<epoch>-c<n>-<k>` from epoch 2); the run's journal holds the call's result (`core/procedure.md`) |
| definition | from fleetd; a new version loads at a step boundary | fixed for the call, given by the script; no sync |
| compaction | every reason (`core/compaction.md`) | `Threshold` only. A compaction or model step on a context at `compaction.max_tokens` does not start: the call fails (`core/procedure.md`, "`agent(opts)`") |
| timers | agent, subagent: yes. Subsession: no | no |
| inbox | every source of `core/inbox.md` | the prompt as its first item, nothing after (as a subsession) |
| channels, `send` | per definition | none: the result is the text of the last model step |
| `state.md` | agent, subagent: yes. Subsession: no | none |
| children | per `core/children.md` | none |
| pause, resume, operator commands | yes | no: fleetd ends the call or the run |
| hooks | `cmd` and `js`, every point | `js` only; `on_receive` never runs (no item is received) |
| context function | yes | yes |
| plug-in output | logged; recovery reads it and never runs the plug-in again (H5) | logged for the dashboard; never read back (H6) |

A tool that the procedure profile lacks (`set_timer`, `cancel_timer`,
`send`, the spawn tools, `end_child`, `list_children`) is not in a
procedure call's tools array: the profile removes it from
`tools.enabled`, and the call's record names what it removed
(`core/procedure.md`, "`agent(opts)`"). Removing is not an error, so
one definition can serve an agent and a procedure call.

A subsession runs the durable profile with the limits of
`core/children.md`. Its plug-ins follow the durable rules: every loop
that agentd runs as a process of its own has one rule.

### Plug-ins

A plug-in is the source text of a JS function, inline in the definition
(H3):

```toml
[[hooks.pre_step]]
name = "no-force-push"
match = { tools = ["bash"] }
js = '''
const cmd = input.step.input.command || "";
if (/git push .*(--force|-f\b)/.test(cmd)) {
  return { verdict: "block", reason: "force push is not allowed" };
}
return { verdict: "allow" };
'''

[context]
js = '''
return { system: [input.default[0] + "\n\nAnswer in English.", input.default[1], input.default[2]] };
'''
```

- **Form.** The source is the body of a function of one parameter,
  `input`. Its `return` value is the output. The function is not
  `async`: nothing it could await exists. A returned promise is bad
  output.
- **Versioned with the definition.** The source is part of the
  definition text, so the definition version (glossary) names it, and
  fleetd keeps every version (`fleetd/definitions.md`). A plug-in has
  no file path, no module and no `import`.
- **Input and output.** One JSON value in, one JSON value out. Each plug
  point defines both (`core/hooks.md`, `core/context.md`). Every input
  has `v` (1), `point`, `agent` and `now`.
- **Source hash.** `sha256:<hex>` of the source text, as UTF-8 bytes.

### Sandbox

A plug-in runs in the codemode runtime (`core/codemode.md`, "Script
environment", "Process"): QuickJS, in the child `daffy-tool-exec
<agentd> codemode` as the tool user (H4). The same contract holds in
both profiles.

| global | meaning |
|---|---|
| `input` | the parameter: the plug point's input |
| `console.log`, `console.error` | a line in the run's `logs` |

Nothing else. No `execute`, no `fetch`, no file system, no timers, no
modules. The plug-in is a pure function of `input`:

- `Date.now()` and `new Date()` give `input.now`. The clock does not
  move.
- `Math.random()` is a PRNG seeded from the first 8 bytes of the sha256
  of the canonical JSON of `input`, the form of codemode's `args_hash`.
- The same source, input and `runtime` thus give the same output and
  the same `logs`.

The child gets one start line and answers with log lines and one
`done` line, as a codemode script does:

| direction | line |
|---|---|
| agentd → child | `{"start":{"plugin":{"source":…,"input":…},"seed":…,"now_ms":…,"memory_max":…,"timeout_ms":…}}` |
| child → agentd | `{"log":{"stream":"out"\|"err","line":…}}` |
| child → agentd | `{"done":{"return":…}}`, `{"done":{}}` or `{"done":{"error":…}}` |

A `call` line from a plug-in child is a bad line. `timeout_ms` is the
plug point's timeout (`hooks.timeout` or the hook's own, `context.timeout`)
and counts from the spawn. `memory_max` is `plugins.memory_max`.

### Plug-in run

Each run of a plug-in gives one `PluginRun`. It is stored in the event
that commits the plug-in's output: `hook_verdict` (`core/hooks.md`) or
the `Prefix` (`core/compaction.md`).

```rust
struct PluginRun {
    source: Hash,          // sha256 of the source text
    runtime: String,       // codemode's runtime string, e.g. rquickjs-0.15.0/sandbox-2
    logs: String,          // console lines in order, "out: " or "err: " first; cut at 4 KB
    duration_ms: u64,
}
```

The output itself is in the event: a verdict, its reason and a new
output or body; or the system blocks of a prefix.

## Functions

- `plugin::run(source, input, timeout, memory_max) -> Ran`, where
  `Ran { output: Result<Json, PluginError>, run: PluginRun }`: start
  the child, send the start line, collect the log lines and the `done`
  line, kill the child at the timeout. The run comes back with an error
  too, so every event of a plug-in has its `PluginRun`. `PluginError` is one of `timeout`, `memory`, `exception`
  (`done.error`), `no_return` (`{"done":{}}`), `bad_output` (the plug
  point's check), `runtime` (the child crashed or wrote a bad line). The
  caller maps an error to its point's rule: a hook's `on_error`, the
  context function's fallback.
- `plugin::check(source) -> Result<(), String>`: compile the source with
  the sandbox's engine and run nothing. It compiles in the caller's
  process, under a 64 MB limit and a 1 s interrupt, so source that
  breaks out of the function body cannot hold the caller; the error
  names the line (`at line <n>:<col>`, or `at the end of the source`). A definition with a plug-in that does not
  compile is not valid: agentd keeps the last valid definition and
  raises `definition_invalid` (`agentd/startup.md`). From M3, fleetd
  runs the same check before it saves a definition.

### The durable replay rule (H5)

A plug-in's output reaches the agent only through an event that
commits it. Recovery reads that event and never runs the plug-in again:

| plug point | its output commits in | on a rerun |
|---|---|---|
| `pre_step` | `hook_verdict`, before the effect (allow) or with `step_completed{Blocked}` | the logged verdict applies (R13); the plug-in does not run |
| `post_step` | `hook_verdict` with `step_completed` | the effect runs again, so the plug-in runs again on the new output: a new attempt, a new input |
| `on_receive` | `hook_verdict` in the `receive` transaction | the item is in the log; the plug-in does not run |
| `on_idle` | `hook_verdict` with its `system` item (`continue`), or with nothing that recovery reads (`allow`) | an `allow` that did not commit runs again: nothing saw it |
| context function | `Prefix.system` in `compaction_completed`, or the seed blob of a fresh subsession | `build(head)` reads the stored blocks; the plug-in does not run |

A run whose output did not commit had no effect: the plug-in is pure,
and nothing outside the child saw the output. A crash before the commit
thus loses nothing, and the next run may differ only through a
different `input` (`now`, a rerun's new tool output).

A new binary with another `runtime` does not change a logged output.
Unlike a codemode journal, a logged plug-in output needs no runtime
check: it is never run again.

### The procedure profile (H6)

A procedure call is never resumed. Its plug-ins write the same events,
so the dashboard shows them, but nothing reads them back: a lost call
runs again whole, with a new log, and its plug-ins run again on the
new call's inputs.

## Invariants

1. A plug-in has no effect outside its output: no gateway call, no
   network, no file, no clock other than `input.now`.
2. The same source, input and `runtime` give the same output and logs.
3. In the durable profile, a plug-in's output reaches the model or the
   loop only after the event that holds it commits.
4. In the durable profile, recovery never runs a plug-in whose output
   is in the log.
5. The context function and the hooks in effect are those of the
   definition version loaded at the step boundary (`core/hooks.md`,
   invariant 7). A prefix is rendered from the definition at the
   compaction (`core/context.md`, invariant 9).
6. A plug-in's child never runs as the agentd user on a VM with a tool
   user.
7. The profile of a loop is fixed for its life. No definition field
   changes it.

## Failures

| Failure | Behavior |
|---|---|
| The source does not compile | Definition error at load and, from M3, at fleetd's save: `<field>: the JS does not compile: <error at line:col>`. |
| The plug-in throws, times out, passes `memory_max`, returns nothing or returns bad output | `PluginError`. The plug point's rule applies: a hook's `on_error` (`core/hooks.md`), the context function's fallback (`core/context.md`). The error text is cut at 4 KB. |
| The child crashes or writes a bad line | `PluginError{runtime}`, as above. |
| Crash while a plug-in runs, durable | Nothing committed. Recovery follows the table in "The durable replay rule". |
| Crash while a plug-in runs, procedure | The call is lost and runs again whole (`core/procedure.md`, "The replay decision"). |
| A definition with `cmd` hooks for a procedure call | Refused at the call's start (a guard is never dropped in silence, unlike a tool the profile lacks): `hooks.<point> "<name>": a procedure call runs JS hooks only. Give js, not cmd.` |

## Tests

- Given a plug-in that reads `Date.now()` and `Math.random()`, when it
  runs twice on the same input, then both outputs and both `logs` are
  the same, and `Date.now()` equals `input.now`.
- Given a plug-in that calls `execute`, `fetch`, `require` or
  `import`, then it fails with a `ReferenceError` or a syntax error,
  and no request leaves the child.
- Given a plug-in with `while(true){}`, then its child is dead at its
  timeout, and the error is `timeout`.
- Given a plug-in that returns a promise, then the error is
  `bad_output`.
- Given a definition whose plug-in does not compile, then it is not
  valid, the error names the field and the line, and agentd keeps the
  last valid definition.
- Given a VM with a tool user, then a plug-in's child runs as the tool
  user.
- Kill harness (durable): the scripted run has a JS `pre_step` hook, a
  JS `post_step` hook that replaces output and a context function. Kills
  land before and after each plug-in run and each commit. After each
  restart, the log is the log of a run with no kill, `build(head)` gives
  the bytes of the request before the kill, and a test-build counter
  shows no plug-in run for an output already in the log.
- Given a procedure call killed after a JS hook's verdict committed,
  when the run runs the call again, then the new call's log has its own
  `hook_verdict`, and the old log is kept for the dashboard.
- Given one definition with `send` and `set_timer` in `tools.enabled`,
  when a procedure call uses it, then the call's tools array has
  neither, and the call starts.

## Config

| field | default | meaning |
|---|---|---|
| `plugins.memory_max` | `64MB` | runtime memory limit of one plug-in run |

The timeouts are the plug point's: `hooks.timeout` (`core/hooks.md`)
and `context.timeout` (`core/context.md`).

## Not in scope

- A swappable harness: another agent CLI, loop or model client in the
  VM (H1).
- Plug-ins with effects: a plug-in that needs the world is a tool, or a
  step of a procedure (`core/procedure.md`).
- Plug-ins that render the tail or the envelope, or change the tools
  array, the model, `thinking` or `reasoning`: `core/context.md`,
  "Context function".
- The procedure runner, `agent()` and the run journal: `core/procedure.md`,
  `fleetd/procedures.md`.
- JS at the notify hook points: `core/hooks.md`, "JS hooks".
