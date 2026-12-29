# core/codemode

## Purpose

The agent's only path to external tools. The model writes a script. The
script calls `execute` for each external tool call, and only the script's
output reaches the model. agentd logs each call and its result, so a crash
replays the script and does not repeat a call (R3, G1).

## Data

### Tools

Two built-in tools (`core/tools.md`):

| tool | input | output | policy | background |
|---|---|---|---|---|
| `codemode` | `script` (string: the body of an async function) | the script output | Rerun | no |
| `search_tools` | `query`, `limit?` (default 8, at most 50) | one entry per hit | Rerun | no |

Both are in the tools array of every binary (O17), and both are in the
default `tools.enabled` (G8): with no grant, an agent can search the
catalog but call nothing. Their descriptions are
static text: the external catalog never enters the tools array (R8). The
model learns the catalog through `search_tools` (G6).

### `search_tools` output

Every catalog entry that matches, granted or not (G6). One entry per hit,
in BM25 order:

```
github.create_issue: granted
  Create a new issue in a GitHub repository.
  input: {"type":"object","properties":{"owner":...},"required":[...]}
github.delete_repository: not granted. Ask the operator to grant it: daffy tools grant pm github.delete_repository
  Delete a repository.
  input: {...}
github.merge_pull_request: revoked at 2026-11-02T14:00:00Z by dashboard:<email>: <reason>
  ...
```

The status text is fleetd's (`fleetd/gateway.md`, "Search"). No hit gives
`no tools match "<query>". Backends: <names>.`

### Script environment

The script runs in QuickJS (`rquickjs`, G2) as the body of an async
function. Globals:

| global | meaning |
|---|---|
| `execute(tool, args)` | one gateway call. Returns a promise of the result: the tool's JSON result if it has one, else its text. A failure rejects with a `ToolError`. |
| `ToolError` | `{ code, message }`. `code` is one of the codes in "Call results". |
| `console.log`, `console.error` | a line in the output |

Nothing else: no `fetch`, no file system, no timers, no modules, no
`import`. The environment is deterministic:

- `Date.now()` and `new Date()` give the `ts` of the step's first
  `step_started`. The clock does not move during a script, and `Date()`
  gives it as text in UTC, whatever the host's timezone: the child runs
  with `TZ=UTC`.
- `Math.random()` is a PRNG seeded from the step's idempotency key.
- Promises from `execute` resolve in call order: the result of call `n`
  reaches the script only after the results of calls `1..n-1`. A
  `Promise.all` of calls thus sees the same order on every run.

### Output

The model sees the console lines, in order, then `return: <json>` when
the script returns a value other than `undefined`. An uncaught exception
ends the output with `error: <message>` and the outcome is `Error`. The
text is capped as any tool output (`core/log.md`, "Blobs").

An `execute` the script does not await is still answered before the script
ends ("Process"). When its call fails and nothing takes the rejection
(`await`, `then` with a rejection handler, `catch`), the script fails, and
the outcome is `Error`: the output ends with an `error: ` line that names
each such call as `execute("<tool>") (call <n>): ToolError: <message>`, in
call order, after `unhandled rejection: ` (or `unhandled rejections: `
for several). A rejection the script takes is not reported, and a body that
failed keeps its own error.

The nested calls and their results are not in the output unless the
script prints them.

### Call key and number

Each `execute` gets the next `n` (1, 2, ...) in the order the script calls
it. Its idempotency key is `<agent>/<epoch>/<step_id>/<n>` (O22,
`core/step.md`). fleetd builds the key from the caller, the replica's
epoch and the request headers. agentd does not send it.

### Events

| kind | payload | written |
|---|---|---|
| `gateway_call_started` | `step_id`, `attempt`, `n`, `tool`, `args` (JSON), `args_hash` (sha256 of the canonical args), `runtime` | before agentd sends the call |
| `gateway_call_completed` | `step_id`, `n`, `outcome`, `result` (the text or JSON the script gets, rendered once), `duration_ms` | when fleetd's answer arrives |

`outcome` is one of `ok`, `tool_error`, `not_granted`, `revoked`, `gone`,
`unknown_tool`, `backend_failed`, `unknown`, and from M7 `writes`. Each event commits on its
own. `result` is capped at `gateway.max_result` (`fleetd/gateway.md`).

`runtime` names the script runtime and its version, for example
`rquickjs-0.15.0/sandbox-3`. A replay with another `runtime` does not run
(see "Replay").

### Call results

| outcome | the script gets |
|---|---|
| `ok` | the result |
| `tool_error` | `ToolError{tool_error}`: the tool's own error text |
| `not_granted` | `ToolError{not_granted}`: `tool <tool> is not granted to <agent>. Ask the operator: daffy tools grant <agent> <tool>` |
| `revoked` | `ToolError{revoked}`: `tool <tool> was revoked at <time> by <actor>: <reason>` |
| `gone` | `ToolError{gone}`: `tool <tool> is no longer offered by backend <backend> (gone since <time>). Use search_tools.` |
| `unknown_tool` | `ToolError{unknown_tool}`: `tool <tool> does not exist. Use search_tools.` |
| `backend_failed` | `ToolError{backend_failed}`: `backend <backend> failed before the call was sent: <error>. The call did not run.` |
| `unknown` | `ToolError{unknown}`: `call <n> (<tool>) was interrupted: outcome unknown. Check before you call it again.` |
| `writes` | `ToolError{writes}`: `tool <tool> writes. A subsession has gateway reads only: put the write in your result, and your parent makes it.` (M7, A19; `fleetd/gateway.md`, check 8) |

A call that fleetd refuses (kill switch, agent hold, `not_logged`) does
not reach the script: the step ends (see "Functions").

### Process

The script runs in a child process, `daffy-tool-exec <agentd> codemode`,
as the tool user, the way file tools run `tool-io` (`agentd/vm.md`, "How a
tool runs as `agent`"; O14, P6, G3). The
model writes the script, so a flaw in the runtime must not reach `<data>`.
On the laptop (no tool user) the child runs as the operator.

The child has no DB, no network and no file access by design: it reads
requests on stdin and writes on stdout, one JSON object per line.

| direction | line |
|---|---|
| agentd → child | `{"start":{"script":…,"seed":…,"now_ms":…,"memory_max":…,"timeout_ms":…}}` |
| child → agentd | `{"call":{"n":…,"tool":…,"args":…}}` |
| agentd → child | `{"result":{"n":…,"outcome":…,"value":…}}` |
| child → agentd | `{"log":{"stream":"out"\|"err","line":…}}` |
| child → agentd | `{"done":{"return":…}}`, `{"done":{}}` (it returned `undefined`) or `{"done":{"error":…}}` |

The child never sends a gateway call itself. agentd logs, sends and
answers each one. `seed` is the first 8 bytes of the sha256 of the step's
idempotency key. agentd may answer in any order; the child holds an answer
until every earlier call is settled. It sends `done` once the body settled
and every call it made is answered. It stops the script itself after
`timeout_ms` of running JavaScript (waits for answers do not count) and
when the runtime passes `memory_max`; agentd's kill at
`tools.codemode.timeout` stays the backstop.

## Functions

- `codemode::run(script, ctx) -> ToolOutput`: the effect of a `codemode`
  step, attempt 1 or a rerun.
  1. Read the step's journal: its `gateway_call_started` and
     `gateway_call_completed` events.
  2. If the journal has calls and its `runtime` is not this binary's →
     the step completes `Interrupted` with `the script runtime changed
     from <old> to <new> since this step started. Calls that ran:
     <n tool outcome>. Run the rest in a new script if needed.` No call is
     sent; each open call gets `gateway_call_completed{unknown}` first.
  3. Start the child. For each `call` line, with `n` from the child:
     - more than `tools.codemode.max_calls` → answer `ToolError` with
       `the script made more than <max> calls. Split the work.`
     - a journal entry `n` with another `tool` or `args_hash` → stop the
       child. The step completes `Error`: `the script took another path
       on replay at call <n>: logged <tool>, now <tool>.` When the tools
       are the same and only the args differ, the text ends `now <tool>
       with other args.`
     - a completed entry `n` → answer its logged result. No request.
     - a started entry `n` → send the call again (same key; fleetd
       answers from its record).
     - no entry → append `gateway_call_started`, commit, send.
     Then append `gateway_call_completed` and commit before the answer
     goes to the child. At most `tools.codemode.parallel` calls are in
     flight at once.
  4. On `done`, or at `tools.codemode.timeout` (the child is killed),
     build the output. The timeout counts from the child's spawn, so its
     startup (the switch to the tool user, the runtime's load) spends the
     same budget as the script: on a slow VM a short timeout leaves the
     script less than it says.
- Calls to fleetd follow `core/step.md`, "Calls to fleetd":
  - unreachable: retry with backoff, no limit. The timeout does not run
    while agentd waits for fleetd.
  - refused (`kill_switch`, `agent_stopped`, `not_logged`): stop the
    child. The step completes `Blocked` with fleetd's reason and the calls
    that ran. agentd pauses the agent by `Fleetd`.
  - rejected (any other answer that a retry would not change, such as an
    HTTP 4xx): stop the child. The step completes `Error`: `gateway call
    <n> failed: <text>. Calls that ran: <list>.` Unlike a rejected model
    call, agentd does not pause the agent: the model reads the error.
  - A refused or rejected call did not run. It is left out of "Calls that
    ran", and the `gateway_call_completed` that closes it when the step
    ends (invariant 5) has outcome `unknown` with fleetd's text as its
    result: `fleetd refused the call: <reason>`, or the rejection text.
    Calls already in flight still get their answers logged; queued calls
    are not sent.
- `search_tools::run(query, limit) -> ToolOutput`: `GET /v1/tools/search`.
  The text is fleetd's. An unreachable fleetd is retried as for a call. A
  refusal or any other answer ends the step `Error` (`fleetd refused the
  search: <reason>`, `the search failed: <text>`) and does not pause the
  agent: a search runs only check 1 (`fleetd/gateway.md`, "Search"), so
  the kill switch and a hold do not refuse it.

Recovery: `codemode` is `Rerun` (`core/step.md`). A rerun replays the
script against the journal, so a finished call never runs again and a
call in flight is answered from fleetd's record. A script that the model
must redo after an error is a new step, written by the model.

Hooks: `pre_step` and `post_step` see the `codemode` step (its script and
its output). A nested call is not a step and runs no hook. The gateway's
grant check is the control for each call (G7).

## Invariants

1. A `gateway_call_started` for `(step_id, n)` commits before fleetd gets
   that call.
2. Within one step, `n` is unique per `gateway_call_started`, and each
   `gateway_call_completed` has an earlier `gateway_call_started` with the
   same `n`.
3. A replay sends no call that has a `gateway_call_completed`.
4. Given the same journal, a replay gives the script the same results in
   the same order, and the step's output is byte-identical to a run with no
   kill.
5. When a `codemode` step completes, every one of its
   `gateway_call_started` has a `gateway_call_completed`.
6. The child process never runs as the agentd user on a VM with a tool
   user.

## Failures

| Failure | Behavior |
|---|---|
| Crash during a script | The step is in flight. The rerun replays the journal (Functions). |
| Crash after fleetd got call `n`, before `gateway_call_completed` | The replay sends call `n` again with the same key. fleetd answers its stored result, or `unknown` (`fleetd/gateway.md`). |
| The script loops or blocks | Killed at `tools.codemode.timeout`. Outcome `Error`: `timed out after <t>. Calls that ran: <list>`. |
| The script uses too much memory | The runtime stops it. Outcome `Error`: `script used more than <memory_max>`. |
| The child crashes or writes a bad line | Outcome `Error`: `script runtime failed: <error>`. Calls in its journal stay logged. |
| The replay takes another path | Outcome `Error` (Functions, step 3). |
| A new binary with another runtime | Outcome `Interrupted` (Functions, step 2). |
| The step crashes agentd `limits.poison` times | Outcome `Poisoned` (`core/step.md`, `recover()`). Each open call is completed `unknown` first. |
| Kill switch or hold during a script | Outcome `Blocked`. The agent pauses by `Fleetd`. |

## Tests

- Given a script with 3 calls, when the kill harness kills agentd after
  call 2 completes and restarts it, then the fake backend has each key
  once, and the output is byte-identical to a run with no kill (M5 test 1).
- Given a kill after fleetd sent call 2 but before agentd logged its
  `gateway_call_completed`, then the backend has call 2 once, and the
  script gets the stored result.
- Given a revoked tool, when a script calls it, then `execute` rejects with
  `tool <tool> was revoked at <time> by <actor>: <reason>`, and the backend
  has no call (M5 test 2).
- Given a tool that the agent's grants do not cover, then `search_tools`
  returns it with `not granted` and the fix, and `execute` rejects with
  `not_granted` (M5 test 3).
- Given `Promise.all` of 3 calls whose answers arrive in reverse order,
  then the script sees them in call order, and a replay gives the same
  output.
- Given a script that reads `Date.now()` and `Math.random()`, when it
  reruns after a kill, then both values are the same.
- Given a journal whose call 2 has another tool than the replay's call 2,
  then the outcome is `Error` and names both tools.
- Given a journal from runtime `quickjs-A`, when a binary with `quickjs-B`
  recovers the step, then the outcome is `Interrupted`, the text lists the
  calls, no call is sent, and each open call is completed `unknown`.
- Given `while(true){}`, then the child is dead after
  `tools.codemode.timeout`, and the outcome is `Error`.
- Given the kill switch on at call 3, then the step is `Blocked`, its text
  lists calls 1-2, and the agent is paused by `Fleetd`.
- Given a script that tries `fetch`, `require` or `import`, then it fails
  with a `ReferenceError` or a syntax error, and no request leaves the
  child.
- Given a VM with a tool user, then the child's uid is the tool user's.
- Given `execute('a.b')` with no `await`, when its call fails, then the
  outcome is `Error`, and the text names the call and its `ToolError`; the
  same script with `await` inside `try`/`catch`, or with `.catch`, is
  unchanged.
- Given fleetd down for 10 minutes during call 1, then the call completes
  after fleetd returns, and the timeout did not fire.
- Kill harness (M5 test 4): the scripted run has `codemode` steps. After
  each restart, invariants 1-5 hold, and the fake backend has no key twice.

## Config

| field | default | meaning |
|---|---|---|
| `tools.codemode.timeout` | `300s` | wall time of one script from the child's spawn, not counting waits for an unreachable fleetd |
| `tools.codemode.memory_max` | `256MB` | runtime memory limit |
| `tools.codemode.max_calls` | `100` | `execute` calls per script |
| `tools.codemode.parallel` | `4` | calls in flight at once |

## Not in scope

- The gateway, its checks, its call record and the backends:
  `fleetd/gateway.md`.
- Grants, the catalog and revocation: `fleetd/gateway.md`.
- A notice to the agent when the operator grants or revokes a tool. The
  agent learns at `search_tools` or `execute` (later: a `system` item, R8,
  `daffy-648b`).
- Built-in tools inside scripts (`read`, `bash`). Scripts reach only
  external tools.
- `store`/`load` state between scripts. The agent has `state.md` and
  files.
