# core/hooks

## Purpose

A hook is an external executable or a JS plug-in that agentd calls at a
hook point. A gate hook can change what happens, and the log records its
verdict. A notify hook only observes.

Status: the JS hooks ("JS hooks" and every line that names `js`) were
approved by the operator on 2026-12-04 (daffy-96c58b; H7). The plug-in
runtime and the profiles are in `core/harness.md`.

## Data

### Hook points

| point | kind | runs | verdicts | on error default |
|---|---|---|---|---|
| `pre_step` | gate | before the effect of each step (`core/step.md` step 2) | `allow`, `block` | `block` |
| `post_step` | gate | after the effect, before `step_completed` | `allow`, `replace` (tool steps only) | `allow` |
| `on_receive` | gate | in `inbox::receive`, after `wake_policy`, before the transaction | `allow`, `wake`, `defer`, `drop`, `replace` | `allow` |
| `on_idle` | gate | when the loop is about to go idle, before the `Idle` compaction check | `allow`, `continue` | `allow` |
| `on_start` | notify | after `agentd_started` | none | — |
| `on_stop` | notify | before `agentd_stopping` commits | none | — |
| `pre_compaction` | notify | before `compaction_started` | none | — |
| `post_compaction` | notify | after `compaction_completed` | none | — |

- `allow`: no change.
- `block`: the step completes as `Blocked` with the hook's reason.
- `replace`: the hook gives a new output (`post_step`) or a new body
  (`on_receive`). The model sees the new text, and the log stores only the
  new text. Use: redaction of a secret before it reaches the log.
- `wake`, `defer`, `drop`: replace the `wake_policy` verdict. This is the
  seam for a future triage model.
- `continue`: the agent does not go idle. agentd receives a `system` item
  with the hook's reason. The item wakes the agent, so the next model call
  delivers it. Use: a check such as "tests must pass before you stop".
  After `hooks.idle_max_continues` continues in one turn, agentd skips the
  `on_idle` hooks, goes idle and raises `idle_continue_cap`.

No hook can stop a compaction. A blocked compaction could push the context
to `compaction.max_tokens`.

A model step has no `replace`. A provider response carries signatures that a
change would break.

### Definition

```toml
[[hooks.pre_step]]
name = "no-rm-rf"                  # unique per point
cmd = ["/opt/daffy/hooks/no-rm-rf", "--strict"]
match = { tools = ["bash"] }       # optional; see "Match"
timeout = "5s"                     # optional; default hooks.timeout
on_error = "block"                 # optional; default from the point table
```

`on_error` is a verdict of the point other than `replace`: an error gives
no new output.

A hook has exactly one of `cmd` and `js` ("JS hooks"). The path checks
below are for `cmd`.

Hooks are policy, not containment. They run as the agentd user, so a hook
that the agent can change is no guard. Validation (`agentd/startup.md`)
thus checks that the agent cannot write:

- `cmd[0]`, and each of its parent directories;
- each other element of `cmd` that is an absolute path;
- the interpreter of `cmd[0]`, if `cmd[0]` starts with `#!`.

The files must be in the Nix store from M3, or in a root-owned directory
before M3. A path passes if it is outside `tools.workdir`, and it and each
directory above it (as written and after symlinks) is owned by root and
not writable by group or others. A sticky directory (`/nix/store`, `/tmp`)
may be group- or world-writable. A `cmd[0]` with no `/` is found in
`hooks.path`. The `#!` interpreter is the first word after `#!`. A failed check, or a missing file, is a definition error that
names the path and its owner. `PATH` for a hook is `hooks.path`, not
agentd's `PATH`.

Match fields, all optional, all must match:

| field | matches |
|---|---|
| `tools` | tool name in the list. A model step never matches a `tools` filter. |
| `steps` | `model` or `tool` |
| `sources` | source family of the inbox item (`on_receive` only) |

### JS hooks

H7. A hook table can give `js`, the source of a plug-in
(`core/harness.md`), in place of `cmd`:

```toml
[[hooks.post_step]]
name = "redact-tokens"
match = { tools = ["bash"] }
js = '''
const out = input.output.replace(/ghp_[A-Za-z0-9]{36}/g, "[redacted]");
return out === input.output ? { verdict: "allow" } : { verdict: "replace", output: out };
'''
```

- **Gate points only.** `js` is valid at `pre_step`, `post_step`,
  `on_receive` and `on_idle`. A plug-in is pure, so at a notify point
  it could change nothing. A `js` hook at a notify point is a definition
  error: `hooks.<point> "<name>": js is for the gate points (pre_step,
  post_step, on_receive, on_idle). A notify hook needs cmd.`
- **One protocol.** `input` is the object that a `cmd` hook reads on
  stdin ("Protocol"), and the function returns the object that a `cmd`
  hook writes to stdout. `name`, `match`, `timeout` and `on_error`
  mean the same for both kinds, and `cmd` and `js` hooks of one point
  run as one chain, in definition order.
- **Errors.** Every `PluginError` (`core/harness.md`, "Functions")
  gives the hook's `on_error` verdict with `error` set, as a bad exit
  of a `cmd` hook does.
- **No path check.** The source is in the definition, which the agent
  cannot write from M3 (O14). A parent writes its subagent's definition
  and can give it JS hooks (H10): they change only the child's verdicts.
- **Profiles.** The durable profile reuses a logged verdict as for a
  `cmd` hook (R13, `core/harness.md`, "The durable replay rule"). A
  procedure call runs `js` hooks only, and its `on_receive` never
  runs: its one item, the prompt, is written with its log.
- **Environment.** A JS hook has no environment, working directory or
  `PATH`: it reads only `input`. `hooks.path` does not apply.

### Protocol

agentd starts the command with no shell. stdin gets one JSON object, then
EOF. The hook writes one JSON object to stdout and exits 0.

Input:

```json
{
  "v": 1,
  "point": "pre_step",
  "agent": "pm",
  "now": "2026-10-25T21:03:00Z",
  "step_id": 412,
  "attempt": 1,
  "step": { "kind": "tool", "name": "bash", "input": { "command": "ls" } },
  "output": null,
  "item": null
}
```

- `step` for a model step: `{ "kind": "model", "model": ..., "tokens": ...,
  "turn_steps": ... }`. `tokens` is `context::size()`. `turn_steps` is in
  the glossary (`README.md`). The hook never gets the request. Use: a
  budget gate or a loop gate.
- `output`: the step output, for `post_step` only.
- `item`: the inbox item and the `wake_policy` verdict, for `on_receive`
  only: the item's JSON object with `body` (the current body, after any
  earlier `replace`) and `verdict` (`wake`, `defer` or `drop`, after any
  earlier hook's change) set.
- `continues`: for `on_idle` only. The number of `continue` verdicts in
  this turn, counting the earlier hooks of this chain. The chain stops when
  it reaches `hooks.idle_max_continues`.
- `step_id`, `attempt`, `step`: null where they do not apply.

Output:

```json
{ "verdict": "block", "reason": "rm -rf is not allowed", "output": null }
```

- `output`: the new output or body, for `replace` only.

Environment: only `DAFFY_AGENT`, `DAFFY_HOOK_POINT`, `DAFFY_HOOK_NAME`,
`PATH` (= `hooks.path`) and `HOME`. Working directory: `tools.workdir`
(`core/tools.md`). The hook runs as the agentd user.

agentd writes stdin and reads stdout and stderr at the same time, so a
hook that writes before it reads all of stdin does not block. stdout over
1 MB is bad JSON.

### Event

```rust
struct HookVerdict {          // event kind: hook_verdict
    point: HookPoint,
    hook: String,             // the hook's name
    verdict: Verdict,
    reason: String,
    error: Option<String>,    // set if the verdict came from on_error
    duration_ms: u64,
    replaced_hash: Option<Hash>, // sha256 of the output before replace
    js: Option<PluginRun>,    // a JS hook's run (core/harness.md); None for cmd
}
```

`js` is an optional field of `hook_verdict` v1, left out for a `cmd`
hook. A binary that predates it reads the payload and ignores the field,
so a rollback reads the log and no new payload version is needed
(`core/log.md`, "Schema rollout").

Only gate hooks write `hook_verdict`. Notify hooks write nothing unless they
fail. A notify failure is a log line in agentd's stderr, not an event.

## Functions

- `run_gate(point, input) -> Verdict`: run the matching hooks of a point in
  definition order. A `block` or `drop` stops the chain. A `replace` passes
  the new output to the next hook. Append one `hook_verdict` per hook that
  ran.
- `logged(step_id, attempt, point) -> Option<Vec<HookVerdict>>`: the
  verdicts already in the log. `pre_step` looks up by `step_id`.
  `post_step` looks up by `step_id` and `attempt`.
- `run_notify(point, input)`: start the matching hooks and do not wait.
- Commit order: `core/log.md`, "Transactions". A `pre_step` `allow`
  verdict commits before the effect. A `block` commits with its
  `step_completed{Blocked}`. A `post_step` verdict commits with its
  `step_completed`. An `on_receive` verdict commits in the `receive`
  transaction. An `on_idle` `continue` commits with its `system` item.

## Invariants

1. A `pre_step` hook runs at most once per step. A rerun uses the logged
   verdict (R13).
2. A `post_step` hook runs at most once per attempt. A rerun runs the effect
   again, so the output can differ.
3. Every gate verdict that changes a result is a `hook_verdict` event.
4. A hook error, a timeout, a non-zero exit or bad JSON gives the hook's
   `on_error` verdict, with `error` set.
5. A `replace` stores only the new output. The old output exists only as
   `replaced_hash`.
6. A notify hook cannot change any result, and agentd never waits for it.
7. The hooks in effect are those of the definition version that is loaded
   at the step boundary. A definition change takes effect at the next step.
8. No hook can stop or delay a compaction.
9. The `on_idle` hooks give at most `hooks.idle_max_continues` continues
   in one turn.
10. A JS hook follows invariants 1-9 as a `cmd` hook does, and
    every `hook_verdict` of a JS hook has `js` set.

## Failures

| Failure | Behavior |
|---|---|
| Hook times out | Kill the process group. Apply `on_error`. |
| Hook exits non-zero or writes bad JSON | Apply `on_error`. stderr goes in `error`, cut at 4 KB. |
| Hook gives a verdict that its point does not allow | Same as bad JSON. |
| A hook path that the agent can write | Definition error. agentd keeps the last valid definition and raises `definition_invalid`. From M3, fleetd rejects the definition on save. |
| Hook executable missing at load | Definition error, as above. |
| Hook executable removed after load | Same as a non-zero exit: apply `on_error`. |
| Crash after `hook_verdict`, before the effect | The step is in flight. The rerun uses the logged `pre_step` verdict. |
| A JS hook throws, times out, passes `plugins.memory_max` or returns bad output | Apply `on_error`. `error` holds the `PluginError` and its text, cut at 4 KB. |
| A JS hook that does not compile, or `js` at a notify point, or both `cmd` and `js`, or neither | Definition error, as for a writable path. |

## Tests

- Given a `pre_step` hook that blocks `bash`, then the effect does not run,
  and the log has `hook_verdict` then `step_completed{Blocked}`.
- Given a logged `pre_step` verdict, when recovery reruns the step, then the
  hook is not called.
- Given a `post_step` hook that replaces output, then the model sees the new
  output, the log has only the new output, and `replaced_hash` is the hash
  of the old output.
- Given a hook that sleeps past its timeout, then its process is killed,
  and its `on_error` verdict applies.
- Given two `pre_step` hooks where the first blocks, then the second does
  not run.
- Given an `on_receive` hook that returns `drop`, then the item is in the
  log with `wake_decided{Drop}`, and it is never delivered.
- Given a hook with `match = { tools = ["bash"] }`, then it does not run for
  `read` or for a model step.
- Given a notify hook that sleeps 60 s, then agentd does not wait for it.
- Given a hook whose `cmd[0]` is in `tools.workdir`, then the definition is
  rejected, and the error names the path.
- Given `cmd = ["/usr/bin/python3", "/home/agent/check.py"]` with a
  writable script, then the definition is rejected.
- Given a hook script whose `#!` interpreter the agent can write, then the
  definition is rejected.
- Given an `on_receive` hook that replaces a body, then the log has only
  the new body.
- Given a hook that writes 100 KB to stdout before it reads stdin, then
  agentd does not block.
- Given a `pre_step` hook on model steps, then its input has `tokens` and
  `turn_steps`, and no request.
- Given an `on_idle` hook that returns `continue` with reason `tests fail`,
  then the agent does not go idle, and the next envelope has a `system`
  item with `tests fail`.
- Given an `on_idle` hook that always returns `continue`, then after
  `hooks.idle_max_continues` continues the agent goes idle, and the log has
  an alert.
- Given a `pre_compaction` hook that exits non-zero, then the compaction
  runs.
- Given a hook added to the definition, then it runs from the next step on,
  not in the current step.
- Given a JS `pre_step` hook that blocks `bash`, then the log
  has `hook_verdict` with `js` set (its source hash, runtime and logs),
  then `step_completed{Blocked}`.
- Given a logged verdict of a JS `pre_step` hook, when recovery
  reruns the step, then the plug-in does not run.
- Given a JS `post_step` hook that replaces output, then the
  model sees the new output, and `replaced_hash` is the hash of the old.
- Given a JS hook that throws, then its `on_error` verdict
  applies, and `error` holds the exception.
- Given a `cmd` hook and a JS hook at one point, then they run
  in definition order, and a `replace` of the first reaches the second.
- Given `js` at `on_start`, or a hook with both `cmd` and
  `js`, then the definition is not valid, and the error names the hook.
- Given an `on_idle` JS hook that returns `continue` when
  `input.continues` is 0 and `allow` after, then the agent gets one
  `system` item with the reason, takes one more model step, and goes
  idle.

## Config

| field | default | meaning |
|---|---|---|
| `hooks.<point>` | empty | list of hooks for a point |
| `hooks.timeout` | `5s` | default timeout per hook |
| `hooks.idle_max_continues` | 3 | `on_idle` continues in one turn |
| `hooks.path` | `/run/current-system/sw/bin:/usr/bin:/bin` | `PATH` for every hook |

### Hook table keys

Not a field of its own: a key of each `hooks.<point>` table
(`agentd/definition.md`, "Fields"). A JS hook's memory limit is
`plugins.memory_max` (`core/harness.md`).

| key | default | meaning |
|---|---|---|
| `js` | not set | the source of a JS hook; exactly one of `cmd` and `js` |

## Not in scope

- In-process hooks. A `cmd` hook is an external executable, and a JS
  hook runs in the sandbox child (`core/harness.md`).
- JS at the notify points, and JS hooks with effects (H4, H7).
- A hook that rewrites a model request. A rewrite breaks the cache and
  `core/context.md` invariant 1.
- Hooks in fleetd.
