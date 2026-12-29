# core/compaction

## Purpose

Compaction is the normal state of a durable agent. A fork of the agent, on
the warm cache, updates `state.md`, moves items to the archive and writes a
handoff. Then the head moves, and the tail keeps only the recent steps.

## Data

```rust
enum CompactionReason {
    Init,          // agentd init: the first prefix. No fork.
    Threshold,     // context::size() >= compaction.compact_at (see should_compact)
    Idle,          // the loop goes idle with a large tail
    ModelSwitch,   // the definition changed model, thinking, reasoning or cache_ttl (R17)
    Operator,      // daffy compact, or the dashboard (M4)
    Emergency,     // daffy compact --emergency. No fork.
}

struct CompactionStarted {     // event kind: compaction_started
    reason: CompactionReason,
    old_head: Seq,
    model: ModelId,            // the model of the fork: the model at old_head
}

struct CompactionCompleted {   // event kind: compaction_completed
    started: Seq,              // the compaction_started event
    new_head: Seq,
    prefix: Prefix,            // core/context.md, "Prefix source"
    state_version: Seq,        // last state_changed at completion
    handoff: String,           // generated (R16)
    fork_steps: u32,
    tokens: Option<CompactionTokens>, // None with no fork, and in older logs
}

struct CompactionTokens {      // an optional field of v1: older binaries ignore it
    before: u64,               // context::size() at old_head when the fork ended
                               // (the fork's own steps do not count)
    after: u64,                // after_compaction(): the size the new head builds
}

struct Prefix {
    definition: String,        // the definition version it was rendered from
    model: ModelId,
    upstream: Option<String>,  // provider.upstream of that definition: the fork of
                               // a model switch pins it (R17). None in older logs
                               // and in a seed: the definition's upstream_for(model)
    thinking: Option<Json>,
    reasoning: Option<Reasoning>, // how hard the model reasons (core/context.md)
    cache_ttl: String,
    identity: String,          // rendered identity text
    tools: String,             // the tools array, canonical JSON (core/tools.md)
    system: Option<Vec<String>>, // the context function's blocks (core/context.md); None: the default blocks
    plugin: Option<PluginRun>, // the context function's run, also on its fallback (core/harness.md)
}

struct CompactionFailed {      // event kind: compaction_failed
    started: Seq,
    error: String,
}
```

Every step inside a fork has the source `compaction:<started seq>`. The tail
never renders these steps (`core/context.md`).

`Prefix` is rendered from the current definition and binary in the
transaction of `compaction_completed`. It stays fixed until the next
compaction.

### Fork tools

The fork uses the same tools array as the last request. A change to the
array would break the cache (R8). There are no compaction-only tools. The
fork moves items to the archive with `<archive>` blocks in its final
message (O18).

Inside a fork, the permit check allows only `read`, `write`, `edit` and
`search`. A call to any other tool is `Revoked`.

### Fork output

The fork ends when a model step ends its turn with no tool calls. The text
of that final message must hold this format:

```
<archive about="2026-10-20">one item</archive>
<archive>an item with no date</archive>
<handoff>what the agent was in the middle of, and what it does next</handoff>
```

- Zero or more `<archive>` blocks. `about` is optional, an ISO 8601 date or
  date-time in the definition's `timezone`.
- Exactly one `<handoff>` block, not more than `limits.handoff_bytes`.
- Text outside the blocks is ignored.

`check_output` fails if:

- the handoff is missing, or there is more than one;
- the handoff is over `limits.handoff_bytes`;
- an `about` value does not parse;
- `state.md` is over `limits.state_bytes`.

On the first failure, agentd sends the error to the fork as a user message,
and the fork runs again. The error names each problem and the limit. On a
second failure:

- a parse error → the compaction fails;
- only `state.md` over the cap → the compaction completes, and agentd
  raises `state_over_cap`.

### Fork prompt

The fork request is `context::build(old_head)` plus one user message: the
text of `compaction.prompt`. The default text tells the fork to:

1. Update `state.md`: add what the agent now knows, prune what is done or
   stale, and give each entry the date that it was added or last confirmed.
2. Move items that are still true but no longer needed every turn to the archive,
   as `<archive>` blocks with an `about` date.
3. Make `state.md` smaller than `limits.state_bytes`.
4. End with a `<handoff>` block: what the agent was in the middle of, and
   what it does next. Short-term only. No content that is in `state.md`.
   Then the fork ends its turn, in the format of "Fork output".

The prompt goes at the end of the request, never in `system`, so the fork
reads the whole prefix from cache. The exact default text is in the source
code, with a test that it covers these four points and the output format.

### Model windows

`compaction.max_tokens`, `compact_at` and `keep_tokens` are the thresholds
of a model with no declared context window. `compaction.models` declares
one, in tokens, for a model that the definition names:

```toml
[compaction.models]
"anthropic/claude-haiku-4.5" = 200000
```

Each key is the definition's own `model` or one of its `children.models`
(`core/children.md`). For a model whose window is declared, the thresholds
are the values above, scaled under the window (`Compaction::thresholds_for`):

- `max_tokens` is the smaller of `compaction.max_tokens` and 3/10 of the
  window;
- `compact_at` is the smaller of `compaction.compact_at` and 89% of that
  `max_tokens`;
- `keep_tokens` is the smaller of `compaction.keep_tokens` and a 15th of
  that `max_tokens`.

Those ratios are the defaults themselves for a 1M window (300000, 267000,
20000), so declaring a 1M window changes nothing. A model with no declared
window keeps the definition's thresholds: Daffy never guesses a model's
window, and a definition that spawns on a model with a smaller one declares
it here. A value the file writes is the operator's: one at or over the
model's window is not valid (see "Failures"), never silently scaled.

A child runs on its own model, so it needs its own thresholds: a
subsession's definition keeps the `compaction.models` windows of the models
it runs on, and `spawn_subagent` writes them into the child's definition
(`agentd/definition.md`, "A child's definition"). A child on a model whose
window is under the parent's `compact_at` then compacts at its own
`compact_at`, before the provider rejects the request.

## Functions

- `should_compact() -> Option<CompactionReason>`: called by the loop at each
  step boundary, before `inbox::deliver`. Checks in this order:
  `ModelSwitch`, `Operator` (a request from the cli is pending),
  `Threshold`. `Idle` is checked
  when the loop is about to go idle, after the `on_idle` hooks allow it
  (`core/hooks.md`): tail tokens over
  `compaction.idle_min_tokens`.
  - `Threshold`: the tail has a step of its own, and `context::size()` is
    at `compaction.compact_at` or more. If the compaction that set the
    head left the context at or over `compact_at` (`after_compaction()`),
    another compaction now would leave the same context. Then `Threshold`
    waits until `size()` reaches `rearm_at(after)`: halfway from `after` to
    `compaction.max_tokens`. The agent works in one half of the room that
    is left, and the next fork has the other half. With `after` at or over
    `max_tokens`, `Threshold` does not fire until a compaction of another
    reason.
- `after_compaction(head) -> u64`: `context::size()` right after the
  `compaction_completed` that set `head`: the estimate of the request that
  the log up to that event builds. No model step has run on it yet.
- `thresholds_for(model) -> (max_tokens, compact_at, keep_tokens)`: the
  three thresholds `model` runs with: the definition's own, scaled under
  its `compaction.models` window ("Model windows"). It is
  `Compaction::thresholds_for` in `daffy_core::definition`: the
  definition's `compaction` holds the ones its own `model` runs with, and a
  spawn writes the child's window into its text, so the child's parse
  resolves its own.
- `run(reason)`:
  1. Append `compaction_started`. Commit.
  2. Run the fork: model steps and tool steps, as in `agentd/loop.md`,
     until a model step ends its turn with no tool calls, or the fork
     reaches `compaction.max_steps`.
  3. `check_output(final text)`. See "Fork output" for a failure.
  4. Choose `new_head` (see below).
  5. In one transaction: append one `archive_added` event per `<archive>`
     block, append `compaction_completed` with the new `Prefix`, the
     handoff and the tokens before and after, raise `compaction_ineffective` if `after_compaction()` is not
     below `compaction.compact_at` (invariant 5), and call
     `log::gc_blobs(new_head)`.
- `run_direct(reason, handoff)`: `Init` and `Emergency`. No fork. In one
  transaction: `compaction_started`, then `compaction_completed` with
  `new_head` = the `compaction_started` seq, the new `Prefix`, the current
  state version and the given handoff, `context_plugin_failed` if the
  context function failed, and `gc_blobs`. The alert's stderr line follows
  the commit.
  - `Init`: called by `agentd init`. Empty handoff.
  - `Emergency`: called by `daffy compact --emergency`. The only escape from
    a context that the provider rejects every time. The handoff is fixed
    text: `emergency compaction by the operator at <time>: <reason>. The
    earlier context is gone. Read state.md, and use search for earlier
    events.` It runs while the agent is paused, and it does not resume it.
    An in-progress fork ends with `compaction_failed` first.
- `check_output(text) -> Result<(Vec<ArchiveItem>, String), String>`: the
  checks in "Fork output".
- `choose_head(started) -> Seq`: the earliest cut (it keeps the most
  context) such that the tokens from it to `compaction_started` are not
  more than `compaction.keep_tokens`. A cut is just before an
  `inbox_delivered`, so the tail starts with a user message; with no such
  cut the head is `compaction_started`. The tail never starts on a `tool_result`, and
  it never splits a `tool_use` from its result. For `ModelSwitch`, the new
  head is `compaction_started`: no thinking block from the old model
  reaches the new model.
- `resume()`: called by the loop (`agentd/loop.md`, `next()` step 3). If a `compaction_started`
  has no `compaction_completed` or `compaction_failed`, the fork continues.
  Its context is `build(old_head)` plus its own steps from the log.

## Invariants

1. At most one compaction is in progress.
2. While a compaction is in progress, `inbox::deliver` does not run. Items
   wait in the inbox.
3. The fork uses the model at `old_head`, with the same tools array and the
   same `system` blocks as the last request. Its request starts with the
   last request's bytes (warm cache).
4. The head moves only in a `compaction_completed` event.
5. After `compaction_completed`, `context::size()` is below
   `compaction.compact_at`. The definition makes this possible:
   `keep_tokens < compact_at < max_tokens` for the model that runs, or it
   is not valid. The rest (prefix, `state.md`, handoff) is known only at
   run time: a compaction that breaks the invariant raises
   `compaction_ineffective`, and `Threshold` waits for `rearm_at` (see
   `should_compact`). A compaction never runs again at once because of the
   context it just made.
6. No fork step renders in the tail.
7. `archive_added` events commit only in the transaction of a
   `compaction_completed` event, never alone.
8. A model switch leaves no old-model thinking block in the tail.

## Failures

| Failure | Behavior |
|---|---|
| Crash during the fork | Fork steps are normal steps. `recover()` applies their policies, then `resume()` continues the fork. |
| Fork reaches `compaction.max_steps` without a final message | Append `compaction_failed`. Head does not move. |
| Final message does not parse, twice | Append `compaction_failed`. Head does not move. No archive item is added. |
| Crash after the final message, before `compaction_completed` | The final model step is complete in the log. `resume()` parses it and completes the compaction. |
| Fork ends with `state.md` still over `limits.state_bytes` | The fork gets one retry. Then the compaction completes, and agentd raises `state_over_cap`. No new compaction starts for it. |
| `compaction.max_failures` failures in a row | Raise `compaction_failed`. Pause the agent. |
| Definition with `compaction.keep_tokens` not under `compact_at`, or `compact_at` not under `max_tokens` | Not valid. The `FieldError` names both fields. |
| `compaction.max_tokens` or `compaction.compact_at` written at or over the context window of the definition's `model` | Not valid. The `FieldError` names the model's window and the field, with a value under it. A value the file leaves out scales instead ("Model windows"). |
| `compaction.models` naming a model that is neither the definition's `model` nor one of its `children.models`, or a window that is not a whole number of tokens | Not valid. The `FieldError` names the key and the models it can be. |
| The context after a compaction is not under `compact_at` (identity, tools, `state.md`, handoff and kept tail are too large) | The compaction completes, with one `compaction_ineffective` alert in its transaction. It names the fields to change. `Threshold` waits for `rearm_at`; the agent works on. |
| `context::size()` reaches `compaction.max_tokens` | Must not occur. `compact_at` leaves room for the fork. If it occurs, no compaction (of any reason, `Idle` too) and no model step starts: the agent pauses by `Agentd` with `paused` (`agentd/loop.md`). The operator runs an emergency compaction, then resumes. |
| Provider rejects every request of the context | The agent pauses (`core/step.md`). The operator runs `daffy compact --emergency`. |
| Item arrives during the fork | It waits. The first boundary after `compaction_completed` delivers it. |

## Tests

- Quiz test (M2): plant 20 facts across a scripted run with at least 3
  compactions. After the last one, the agent answers at least 18 about the
  facts correctly, from context or from `search`.
- Given a context at `compaction.compact_at`, then the next step boundary
  runs a compaction, and after it `size()` is below `compact_at`.
- Given a recorded fork, then the fork's request starts with the bytes of
  the last request, and the provider reports cache-read tokens for that
  prefix.
- Given a kill during the fork, when agentd restarts, then the fork
  continues, and the log has one `compaction_completed`.
- Given a context at `compaction.max_tokens`, then no fork and no model
  step starts, the agent is paused by `Agentd`, and the log has
  `alert_raised{paused}`. Given a restart, it stays paused. Given an
  emergency compaction and a resume, the next item gets a model step.
- Given a kill after the fork's final message, when agentd restarts, then
  the compaction completes, and each `<archive>` block is one `archive_added`
  event.
- Given a fork that calls `bash`, then the result is `Revoked`.
- Given a fork that leaves `state.md` over the cap twice, then the
  compaction completes, the log has `alert_raised{state_over_cap}`, and no
  second compaction starts.
- Given a paused agent with a rejected context, when the operator runs
  `daffy compact --emergency`, then the new head is the
  `compaction_started` seq, the handoff is the fixed text, and the agent is
  still paused.
- Given `agentd init`, then the log has one `compaction_completed` with
  reason `Init` and a `Prefix`.
- Given a definition change to `identity`, then `Prefix.identity` changes
  only at the next compaction.
- Given a fork whose request is built, then its tools array is identical to
  the last request's array.
- Given a final message with no `<handoff>`, then the fork gets the parse
  error once. Given a second bad message, then the log has
  `compaction_failed` and no `archive_added` event.
- Given a tail with a `tool_use` near the cut point, then `choose_head`
  keeps the `tool_use` and its result together.
- Model switch (R17): given an agent mid-task, when the definition model
  changes, then the fork runs on the old model, the new head is
  `compaction_started`, the next request uses the new model, and the quiz
  test passes.
- Given an inbox item during the fork, then no `inbox_delivered` event
  exists between `compaction_started` and `compaction_completed`.
- Given a fork that never ends its turn, then after
  `compaction.max_steps` the log has `compaction_failed`, and the head
  does not move.
- Given a definition with `compaction.keep_tokens` at or over
  `compact_at`, or `compact_at` at or over `max_tokens`, then it is not
  valid, and the error names both fields.
- Given a definition whose own `model` has a `compaction.models` window of
  200000, then `compaction.max_tokens` is 60000, `compact_at` 53400 and
  `keep_tokens` 4000, and the agent compacts under the model's window.
- Given `compaction.max_tokens = 300000` and a window of 200000, then the
  definition is not valid, and the error names the window and the field.
- Given a fresh subsession on a child model with a declared window, then
  its definition carries that model's thresholds, and it compacts at its
  own `compact_at`, under its window.
- Given a compaction whose new context is over `compact_at`, then the log
  has one `alert_raised{compaction_ineffective}`, and the next steps over
  `compact_at` do not compact. A step at `rearm_at` compacts.
- Given an agent whose context stays over `compact_at` after a
  compaction, when more items arrive, then the loop runs model steps, not
  another compaction.

## Config

| field | default | meaning |
|---|---|---|
| `compaction.max_tokens` | 300000 | hard ceiling for `context::size()` |
| `compaction.compact_at` | 267000 | `Threshold` trigger; under `max_tokens` |
| `compaction.keep_tokens` | 20000 | tail kept verbatim after a compaction; under `compact_at` |
| `compaction.idle_min_tokens` | 50000 | `Idle` trigger: minimum tail size |
| `compaction.max_steps` | 30 | steps in one fork |
| `compaction.max_failures` | 3 | failures in a row before pause |
| `compaction.models` | none | `<model> = <window>`: a model's context window in tokens; the three thresholds above scale under it ("Model windows") |
| `compaction.prompt` | built-in text | the fork's instruction message |
| `limits.handoff_bytes` | `8KB` | maximum handoff size |

## Not in scope

- The format of `state.md` and the archive: `core/state.md`.
- How context renders the new head: `core/context.md`.
- Summary of summaries. Daffy does not summarize the tail. State is edited,
  and the handoff is short-term only.
