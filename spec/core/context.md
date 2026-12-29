# core/context

## Purpose

Builds each model request from the log. Context is a projection: the same
log and the same head give the same request bytes. The layout keeps the
prompt cache warm between compactions.

Status: the context function ("Context function" and every line that
names it) was approved by the operator on 2026-12-04 (daffy-96c58b; H8,
H9). The plug-in runtime and the profiles are in `core/harness.md`.

## Data

### Layout

Ordered by change rate. Anthropic request shape (O2): `tools`, then
`system`, then `messages`.

| # | Part | Where | Changes when |
|---|---|---|---|
| 1 | tools | `tools` | compaction only |
| 2 | identity | `system` block 1 | compaction only |
| 3 | state snapshot at head | `system` block 2 | compaction only |
| 4 | handoff | `system` block 3 | compaction only |
| 5 | tail | `messages` | each step appends |
| 6 | envelope | last user message | each delivery |

Parts 1-4 are the **prefix**. The prefix is fixed from one compaction to the
next. Parts 5-6 only grow: each request's `messages` start with the previous
request's `messages`, byte for byte.

### Prefix source

Every prefix input comes from the `compaction_completed` event that set the
head (`core/compaction.md`). Nothing in the prefix comes from the current
definition or the current binary.

| part | from `compaction_completed` |
|---|---|
| model, thinking, reasoning | `prefix.model`, `prefix.thinking`, `prefix.reasoning` |
| tools | `prefix.tools`: the array bytes |
| identity | `prefix.identity`: the rendered text |
| state snapshot | the text of `state_version` |
| handoff | `handoff` |

- **Identity text:** rendered at compaction from the definition: `name`,
  `role`, `identity`, the enabled channel families, the operator address
  and the allowed send addresses (`core/channels.md`). With `slack`
  enabled, one more line names the Slack user ids of the agent's own bot
  and of the operator (`operator.slack`), so the model can write `<@U…>`.
  agentd learns the bot's id from fleetd's inbound queue
  (`agentd/channels/slack.md`, "Inbound"); until then the line names only
  the operator's, and a new id takes effect at the next compaction.
- **Children in the identity text** (M7). An agent or a subagent whose
  `tools.enabled` has a spawn tool gets the text of `core/children.md`,
  "Choosing a kind" (A18), and its caps: `children.max_subsessions`,
  `children.max_subagents` and `children.result_max` (A21, A22). A
  subagent's identity text also says: `You are subagent <name> of
  <parent>. You reach your parent, and through it the operator, only with
  send to parent. Your parent reads at most <children.result_max> tokens
  of each message: put details in files and name them.` (A14, A22). Like
  every identity input, these take effect at the next compaction.
- **State snapshot:** the `state.md` text after the fork's edits. A later
  edit appears in the tail as a normal tool call. A state edit thus never
  changes the prefix.
- **Handoff:** marked as generated (R16). A handoff that is not empty
  renders under the line `Handoff from the last compaction (generated
  text, not a source of facts):` and one empty line.
- **Empty blocks.** The API rejects an empty text block. An empty state
  renders as `(state.md is empty)`. An empty handoff renders as `(no
  handoff: this is the first context of this agent)`.
- **Frozen texts.** The placeholder and label texts are in the bytes of
  every stored context. A change to one changes old requests (invariant 1).

Every agent has a `compaction_completed` from its first start: `agentd
init` writes one with reason `Init` (`core/compaction.md`).

A subsession (M7) has no `agentd init`. Its head is its first event,
`subsession_seeded` (`core/children.md`, "Subsession"), until its first
compaction. `build` at that head sends the prefix blob of the seed as
the request's `tools`, `system` and first `messages`, then the
subsession's own tail. The seed's role block is the last block of the
seed, and it states `children.result_max` (A22):

- `fork`: the blob is the parent's request at the start step, the bytes
  that `compaction::fork_request` gives, then the role block. The first
  request of the subsession thus has the bytes of the parent's last
  request before the role block, and the parent's warm cache serves it
  (R8).
- `fresh`: the parent's tools array, an identity rendered from the
  parent's definition, the two placeholder texts of "Empty blocks" (a
  subsession has no `state.md`), then the role block.

A child never sees its parent's `state.md` except as the parent's
context holds it in a fork (A8).

### Context function

H8. `context.js` is the source of a plug-in
(`core/harness.md`) that renders the `system` blocks of a prefix. It is
the one plug point of context assembly.

```toml
[context]
js = '''
const [identity, state, handoff] = input.default;
return { system: [identity + "\n\nReply in English, in short lines.", state + "\n\n" + handoff] };
'''
```

- **When it runs.** Where daffy renders a prefix, and nowhere else: in
  `compaction::run` and `compaction::run_direct` (every reason, `Init`
  and `Emergency` included), for a `fresh` subsession's seed, and at
  the start of a procedure call (`core/procedure.md`). A `fork` subsession
  sends its parent's bytes: no run.
- **What it sets.** The `system` blocks only: 1 to 3 blocks, each a
  text that is not empty. It cannot change the tools array, `model`,
  `thinking`, `reasoning`, `cache_ttl`, the tail or the envelope: the tools array
  changes only at a compaction from `tools.enabled` (R8), and the tail
  and the envelope are stored text (rule 2).
- **Stored, never run again.** The blocks are `Prefix.system` in
  `compaction_completed` (`core/compaction.md`), or the blocks of a
  seed's prefix blob. `build(head)` sends the stored blocks. Recovery,
  a later binary and a later definition never run the function for a
  stored prefix (H5).

Input:

```json
{
  "v": 1,
  "point": "context",
  "agent": "pm",
  "now": "2026-12-04T16:00:00Z",
  "reason": "Threshold",
  "model": "<model id>",
  "definition": { "name": "pm", "role": "...", "identity": "...", "timezone": "UTC" },
  "tools": ["read", "write", "codemode"],
  "identity": "the identity text that daffy renders",
  "state": "the state.md text, or null",
  "handoff": "the handoff, or empty",
  "default": ["identity block", "state block", "handoff block"]
}
```

- `reason`: the `CompactionReason`; `Seed` for a fresh subsession;
  `Call` for a procedure call.
- `identity`: the text of "Identity text", children and Slack lines
  included.
- `state`: `null` where there is no `state.md` (a subsession, a
  procedure call). `handoff`: the raw handoff, with no label.
- `default`: the three blocks that daffy sends with no function, labels
  and placeholder texts included ("Empty blocks"). Returning
  `{ "system": input.default }` gives the same bytes as no function.

Output: `{ "system": ["...", ...] }`. Anything else, an empty array,
more than 3 blocks or an empty text is `bad_output`.

Breakpoints with the function: breakpoint 1 after `system` block 1,
breakpoint 2 after the last `system` block (none when there is one
block: breakpoint 1 is there), breakpoint 3 as below.

Failure (H9): on any `PluginError`, the prefix gets `default`, and
the transaction that stores it raises `context_plugin_failed`
(`core/log.md`, "Alerts"). The compaction completes: its fork's work
is kept, and no compaction runs again for the failure. The next
compaction runs the function again. `Prefix.plugin` holds the run, so
the dashboard shows its logs. At a fresh subsession's seed, the seed gets
`default` and the parent raises `context_plugin_failed` in its own log,
in a transaction of its own when the spawn tool runs; the subsession
starts. Every `context_plugin_failed` has its stderr line after the
commit, `run_direct` (`Init`, `Emergency`) included.

### Cache breakpoints

At most 4 per request (Anthropic limit). Each one uses `prefix.cache_ttl`
(R10, default `1h`).

| # | After | Why |
|---|---|---|
| 1 | `system` block 1 (identity) | Survives a compaction if the tools and identity do not change. |
| 2 | `system` block 3 (handoff) | The full prefix. Survives every step until the next compaction. With a context function: the last `system` block. |
| 3 | the last block of the last message | The rolling breakpoint. The next request reads it from cache. |

### Tail rendering

The tail renders exactly three event kinds. Every other event stays out of
context. Anything else that the model must know goes through the inbox as a
`system` item (`core/inbox.md`, "System items").

| event | renders as |
|---|---|
| `step_completed{Ok}` of a model step | one assistant message: `content` from the provider response, as raw JSON, verbatim |
| `step_completed` of a tool step | one `tool_result` block in a user message, with the step's `tool_use_id`, `ToolOutput.text` and `ToolOutput.is_error`; with an image, `content` is the text block and the image block (`core/provider.md`, "Request body") |
| `inbox_delivered` | its stored envelope text, as a text block in a user message |

A model step with any outcome other than `Ok` renders nothing. It pauses
the agent, and an alert explains why (`core/step.md`).

Events with source `compaction:<seq>` never render. They are fork steps
(`core/compaction.md`).

Rules:

1. Consecutive user-role blocks merge into one user message, in `seq` order.
   A `tool_result` block comes before an envelope block in the same message.
2. Context never renders text again. Each text is rendered once, when its
   event is written, and stored in the event: `ToolOutput.text`
   (`core/step.md`) and the envelope text (`core/inbox.md`). A deploy or a
   change of tz data thus cannot change old request bytes.
3. Outcome text in `ToolOutput.text`, written when the step completes:

   | outcome | `is_error` | text |
   |---|---|---|
   | `Ok` | false | the output |
   | `Error` | true | the output, or the validation message |
   | `Blocked` by a hook | true | `blocked by hook <name>: <reason>` |
   | `Blocked` by fleetd | true | `blocked by fleetd: <reason>` |
   | `Revoked` | true | the `permit` text (`core/tools.md`) |
   | `Interrupted` | true | `interrupted: started <time>, agentd was down <duration>, outcome unknown` |
   | `Poisoned` | true | `not run: this call crashed agentd <n> times` |

### Time format

Every time that the model sees uses one format.

- Absolute: `YYYY-MM-DD HH:MM ±HH:MM` in the definition's `timezone`. The
  envelope's `now` adds the weekday: `(Sat)`.
- Relative: the two largest units, from `d`, `h`, `m`. Examples: `3d 4h`,
  `2h 10m`, `5m`. Under one minute: `<1m`. Past: `<rel> ago`. Future:
  `in <rel>`.
- Both together: `<absolute> (<relative>)`.
- The reference time of a relative time is in the DB: the envelope's
  `now`, or the `ts` of the `step_completed` that holds the text.

### Request

```rust
struct Request {
    model: ModelId,          // prefix.model
    system: Vec<Block>,      // identity, state snapshot, handoff
    tools: Bytes,            // prefix.tools
    messages: Vec<Message>,
    max_tokens: u32,         // from the current definition
    thinking: Json,          // prefix.thinking
    reasoning: Option<Reasoning>, // prefix.reasoning
    cache_ttl: CacheTtl,     // prefix.cache_ttl: 5m or 1h, on every breakpoint
}
```

The exact JSON is in `core/provider.md`. A change to the definition's
`model`, `thinking` or `reasoning` is a compaction (R17). A change to
`max_tokens` takes effect at the next request: it is not part of the cached
prefix.

## Functions

- `build(head) -> Request`: read the `compaction_completed` at the head and
  the events after it, add the breakpoints. A pure function of the DB.
  With `Prefix.system` set, its blocks are the `system` blocks.
- `render_prefix(def, state, handoff, reason) -> (Vec<Block>,
  Option<PluginRun>)`: the `default` blocks, or the context
  function's blocks when `context.js` is set, with the fallback of
  "Context function". Called only where "When it runs" says.
- `render_tail(events) -> Vec<Message>`: the tail rules above.
- `size() -> u64`: the token count of the next request. It uses the `usage`
  of the last model step (input, cache read, cache write and output tokens)
  plus `provider::estimate_messages` for events after that step. Only a model step
  of this context counts: one after the `compaction_completed` that set the
  head, not a fork step. With no such step, `size()` is
  `provider::estimate_request` of the whole request: an image counts as
  `IMAGE_TOKENS`, not as its base64. Compaction reads
  this to decide when to run (`core/compaction.md`).

## Invariants

1. `build(head)` gives the same bytes for the same DB, before and after a
   restart, and in every later binary.
2. Between two compactions, `tools` and `system` are byte-identical in every
   request.
3. Between two compactions, each request's `messages` begin with the
   previous request's `messages`, byte for byte.
4. Every `tool_use` block in the tail has its `tool_result` in the next user
   message.
5. The model sees no text that is not in the DB (`core/step.md` invariant 7).
6. The tail renders only the three event kinds in the tail table.
7. Every time the model sees has an absolute value in the DB. Relative times
   use a reference time that is also in the DB.
8. Generated text (handoff, compaction output) carries a "generated" label.
9. No prefix input comes from the current definition or binary.
10. The context function runs only where a prefix is
    rendered, and a stored prefix is never rendered again. With no
    function, or a function that returns `input.default`, the request
    bytes are those of today's layout.

## Failures

| Failure | Behavior |
|---|---|
| Request is over the model's window | Must not occur: compaction runs first, and tool output has a cap (`core/log.md`, "Blobs"). If the provider rejects the request, the agent pauses. The operator runs an emergency compaction (`core/compaction.md`). |
| Provider rejects a thinking signature | Means that the model or upstream changed without a compaction. The step completes as `Error` (rejected class), and the agent pauses; the `paused` alert names the definition's `thinking` field (`core/step.md`, "Calls to fleetd"). |
| Provider rejects the `thinking` object | The model does not take that shape, and the object is the provider's and depends on the model. The step completes as `Error` (rejected class), the agent pauses, and the `paused` alert names the definition's `thinking` field. |
| Provider rejects the effort level | The model does not take that `reasoning` level. The step completes as `Error` (rejected class), the agent pauses, and the `paused` alert names the definition's `reasoning` field (`core/step.md`, "Calls to fleetd"). |
| Provider reports fewer cache-read tokens than expected | Not an error. The log records it per call (R9). The dashboard shows the cache hit rate. |
| A blob that the tail refers to is missing | `check_integrity` fails at startup (`core/log.md`). |

## Tests

- Given a log and a head, when agentd restarts, then `build` gives the same
  bytes as before the restart.
- Given a log written by binary N, when binary N+1 with a changed outcome
  text and a changed tool description builds the request, then the bytes
  are the same.
- Given 50 steps with no compaction, then each request's `tools` and
  `system` are identical, and each request's `messages` begin with the
  previous one's.
- Given a step that edits `state.md`, then the next request has the same
  `system` blocks, and the tail shows the edit.
- Given a compaction whose fork edits `state.md`, then the state snapshot
  after it holds the edit.
- Given a change to `tools.enabled` or `identity`, then the next request has
  the same `tools` and `system`.
- Given each outcome in the outcome table, then the `tool_result` has the
  listed `is_error` value and text.
- Given two tool results and one envelope at one boundary, then they render
  as one user message: the two `tool_result` blocks, then the envelope.
- Given a recorded provider response with cache usage, then a request with
  the same prefix places the three breakpoints at the listed positions.
- Given events of kind `hook_verdict`, `timer_set` and `agentd_started` in
  the tail, then the tail renders nothing for them.
- Given a new agent, then the first request has the two placeholder texts,
  and no `system` block is empty.
- Given a model step with outcome `Error`, then the tail renders nothing
  for it.
- Given an agent with `spawn_subsession` in `tools.enabled`, then its
  identity text has the "Choosing a kind" text and the caps. Given an
  agent without a spawn tool, then it has neither.
- Given a subagent, then its identity text names its parent and the
  `children.result_max` cap.
- Given a forked subsession, then its first request's bytes, up to the
  role block, equal the parent's last request at the start step.
- Given `context.js` that returns `input.default`, then every
  request's bytes equal those with no `context.js`.
- Given `context.js` that returns two blocks, then the
  request has two `system` blocks, with breakpoints after each, and 50
  steps later the same two blocks.
- Given `context.js` changed in the definition, then the next
  request has the old blocks, and the request after the next compaction
  has the new ones.
- Given a kill after `compaction_completed` with
  `Prefix.system`, when agentd restarts, then `build` gives the same
  bytes, and the function does not run.
- Given `context.js` that throws, then the compaction
  completes with the `default` blocks, and its transaction has one
  `alert_raised{context_plugin_failed}` that holds the error.
- Given `context.js` that returns 4 blocks or an empty text,
  then it is `bad_output`, with the fallback above.
- Given a fresh subsession of a parent with `context.js`, then
  its seed's `system` blocks are the function's output, and `reason`
  was `Seed`.
- Given a fresh subsession of a parent whose `context.js` throws, then
  the seed has the `default` blocks and the parent's log has one
  `alert_raised{context_plugin_failed}` that names the spawn step.

## Config

| field | default | meaning |
|---|---|---|
| `name` | none, required | the agent's name. `[a-z0-9-]+`. Must equal the name in the `agent` table. |
| `role` | empty | one line on what the agent is for. In the identity text. |
| `identity` | none, required | identity text in `system` block 1 |
| `model` | none, required | model id. A change is a compaction (R17). |
| `thinking` | not set | the provider's `thinking` object, sent as is. The shape is the provider's and depends on the model: `{type = "adaptive"}` and `{type = "enabled", budget_tokens = 16000}` are two of them, and models of other families take neither. Not set → left out of the request. A change is a compaction. |
| `reasoning` | not set | how hard the model reasons: `"low"`, `"medium"`, `"high"` or `"max"`, sent as the request's effort level (`core/provider.md`, "Request"). Not set → no level, and the model runs at its provider's default, which differs by model and changes between versions. A value the model does not take is the provider's rejection. A change is a compaction. |
| `max_tokens` | 32000 | output tokens per model call |
| `cache_ttl` | `1h` | TTL on each cache breakpoint (R10). `5m` or `1h`. A change is a compaction. |
| `timezone` | `UTC` | IANA zone for every time that the model sees |
| `context.js` | not set | the source of the context function ("Context function"). Not set → the `default` blocks |
| `context.timeout` | `5s` | timeout of one run of the context function |

## Not in scope

- A plug-in that renders the tail or the envelope, or sets the tools
  array, the model, `thinking` or `reasoning` (H8).
- When compaction runs and what it writes: `core/compaction.md`.
- The content and the versions of `state.md`: `core/state.md`.
- The envelope format: `core/inbox.md`.
- Request JSON, streaming and usage parsing: `core/provider.md`.
- Retrieval from the archive: a tool (`core/state.md`), not a context part.
- What a subsession's seed holds and when it is written: `core/children.md`.
