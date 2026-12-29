# core/provider

## Purpose

Sends one model request and returns one model response. The only upstream is
OpenRouter's Anthropic-shape endpoint (O1, O2). The provider keeps the bytes
that `core/context.md` builds, so the prompt cache stays warm (R9).

## Data

### Provider trait

```rust
trait Provider {
    fn call(&self, req: &Request, key: StepId, attempt: u32) -> Result<Response, ProviderError>;
}

struct Response {
    id: String,                 // the provider's message id
    content: Json,              // the content array as raw JSON, verbatim: every block type
    stop_reason: StopReason,
    usage: Usage,
    upstream: Option<String>,   // the provider that served the call, if reported
}

enum StopReason { EndTurn, ToolUse, MaxTokens, Refusal, Other(String) }

struct Usage {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,    // 5 min and 1 h writes added together
    cost: Option<f64>,          // USD, from OpenRouter
}

enum ProviderError {
    Transport(String),                         // no HTTP response
    Upstream { status: u16, retry_after: Option<Duration>, body: String },
    Rejected { status: u16, body: String },    // 400, 401, 403, 404, 413
    Refused { reason: String },                // fleetd refusal (M3)
}
```

Three implementations:

| impl | use |
|---|---|
| `OpenRouter` | HTTP to `provider.base_url`. Live runs and production. |
| `Faux` | Returns scripted responses in order. Unit tests. |
| `Replay` | Returns recorded responses in model-step order. The gate (milestones rule). |

`Record` mode runs `OpenRouter` and writes each request and response to the
fixture directory, as `<n>.request.json` and `<n>.response.sse`, where `n`
is the model-step ordinal in the run. A retry of a step keeps its ordinal
and overwrites its files. Only a call that returns `Ok` is written. The
`.response.sse` file is a canonical stream of the joined response: each
block whole in its `content_block_start`. Whole strings let `$ROOT`
replace the root in the response too, which deltas split at random
points would not. Record writes the root as `$ROOT`; Replay reads `$ROOT`
as the new root, in the request and the response.

In code, `Provider::call` is async and `key` is the step's `Seq`.
`attempt` is the `attempt` of the step's current `step_started`; only the
path through fleetd sends it.

`Replay` returns response `n` for model step `n`. It also compares the
request with `<n>.request.json`, after it replaces the test's root
directory with `$ROOT` in both. A mismatch fails the test and prints a
diff. Tests use a fake `Clock` (`core/tools.md`), so times match. Thus a
fixture survives a new temp directory, and a real change to the request
still fails.

One part is exempt: the text of system block 1, the identity rendered
from the definition (`core/context.md`, "Prefix source"). When the bodies
differ, Replay compares them again with that text replaced by a fixed
placeholder in both. If they then match, it prints `model step <n>:
definition text differs from recording; replay continues (re-record when
convenient)` to stderr and returns the response. Every other byte (state,
handoff, tools array, messages and their order, model, keys) still must
match. So an edit to an agent's definition (`agents/*.toml`) does not
force a paid re-record. The trade-off: the replayed response came from
the old definition, so the fixture does not show how the model acts under
the new one. An edit meant to change behavior needs a re-record before a
test can rely on that change. Record is unchanged: it writes the whole
request.

### Request body

`POST <provider.base_url>/messages`, `X-OpenRouter-Metadata: enabled`.
M0-M2 add `Authorization: Bearer <key>`. From M3 there is no key, and
agentd adds `x-daffy-step: <step_id>` and `x-daffy-attempt: <attempt>`
(`fleetd/model-proxy.md`). The body is JSON, with keys in this order:

| key | value |
|---|---|
| `model` | `Request.model` |
| `max_tokens` | `Request.max_tokens` |
| `thinking` | `Request.thinking` |
| `output_config` | `{"effort": "low" \| "medium" \| "high" \| "max"}`, from `Request.reasoning`. Not set → the key is left out, and the bytes are the ones of a request with no level. |
| `system` | three text blocks: identity, state snapshot, handoff |
| `tools` | the canonical tools array (`core/tools.md`) |
| `messages` | the tail and the envelope (`core/context.md`) |
| `stream` | `true` |
| `provider` | `{"order": [provider.upstream], "allow_fallbacks": false}`; the fork of a model switch pins the old model's upstream instead (`prefix.upstream`, R17) |
| `session_id` | `provider.session_id` |

- Breakpoints: `cache_control: {"type": "ephemeral", "ttl": <cache_ttl>}`
  on the blocks in `core/context.md`, "Cache breakpoints". No other
  `cache_control`. No top-level `cache_control`.
- No `temperature`, `top_p` or `top_k`. Thinking needs the defaults.
- `output_config` holds only `effort`; daffy sets nothing else in it. A
  level the model does not take is the provider's rejection, with the
  pause hint of `core/step.md`, "Calls to fleetd".
- Serialization is deterministic: fixed key order, no whitespace, no
  floats. The same `Request` gives the same bytes in every binary version.
- Images: a tool output with an image (`core/tools.md`, "`read` of an
  image") renders as a `tool_result` whose `content` is an array: a text
  block with the output text, then `{"type": "image", "source": {"type":
  "base64", "media_type": <media_type>, "data": <standard base64 of the
  bytes>}}`. This is the Anthropic shape; OpenRouter's `/messages` takes
  it for every upstream it serves. There is no other request shape (O1,
  O2). A tool output with no image keeps its `content` string, so old
  request bytes do not change.
  fleetd takes a `/messages` body of up to 32 MiB (the API's limit) and a
  `/replica` push of up to 16 MiB, so one image (5 MiB as base64) fits
  in both (`fleetd/model-proxy.md`, `agentd/replication.md`).

### Streaming

agentd reads the SSE stream and builds the full message from it. Nothing
from a partial stream goes in the log. The step is one `Rerun` step: a
stream that breaks gives `Transport`, and the call starts again from the
beginning.

- `content_block_delta` types: `text_delta`, `input_json_delta`,
  `thinking_delta`, `signature_delta`. agentd joins them in index order.
- A block type that agentd does not know (for example
  `redacted_thinking`) is kept as the raw JSON of its `content_block_start`,
  and any `content_block_delta` for it must be a known delta type. The
  tail sends it back unchanged. agentd never drops content.
- An unknown delta type gives `Rejected`.
- No event for `provider.idle_timeout` → `Transport`. `ping` counts as an
  event.
- The whole call takes longer than `provider.total_timeout` → `TotalTimeout`,
  with phase `Streaming` when the stream had sent events and `NoResponse`
  when none had come. Its class is upstream fails, not unreachable: the same
  request takes the same time, so a retry from the start bills every try
  (`core/step.md`, "Calls to fleetd").
- An `error` event in the stream → `Upstream` with its type.

### Events

The model step logs:

- `step_started.input`: `{model, reasoning?, request_hash, bytes}`. The
  request itself is not stored. `context::build(head)` makes it again.
- `step_completed.output`: the `Response`, with `content` exactly as joined
  from the stream, as raw JSON.

`request_hash` lets recovery and tests check `core/context.md` invariant 1:
a rebuild of the same step gives the same hash.

### Stop reasons

| stop_reason | step outcome | then |
|---|---|---|
| `end_turn` | `Ok` | The loop goes to the next boundary. |
| `tool_use` | `Ok` | The loop runs the tool calls. |
| `max_tokens` | `Ok` | agentd removes a last `tool_use` block that is not complete: its `input_json_delta` text does not parse as JSON, or the stream has no `content_block_stop` for it. A `system` item says `your last response stopped at max_tokens (<n>)` (`core/inbox.md`). |
| `refusal` | `Ok` | The upstream model's own refusal (a content classifier or policy stop), not fleetd's `Refused`. agentd raises the `model_refused` alert (`core/log.md`, "Alerts") and a `system` item says `your last response stopped at refusal, and nothing was sent` (`core/inbox.md`). A subsession whose turn ends here, with no text and no tool call, ends `failed` (`core/children.md`). The log keeps the reason. |
| other | `Ok` | Same as `end_turn`. The log keeps the value. |

### Errors

Each error maps to one class in `core/step.md`, "Calls to fleetd". In
M0-M2 there is no fleetd, and the same classes apply to OpenRouter.

This table is the only map from an HTTP status to a class. `core/step.md`
says what each class does.

| error | when | class |
|---|---|---|
| `Transport` | connect failure, broken stream, no event for `provider.idle_timeout`; from M3, HTTP 502, 503 or 504 with no `x-daffy-upstream` header (the exe.dev edge or fleetd itself) | unreachable |
| `TotalTimeout` | the whole call ran past `provider.total_timeout`: no response yet, or a stream that was still sending events | upstream fails |
| `Upstream` | HTTP 429, 500, 529; HTTP 502, 503 or 504 in M0-M2, or with the `x-daffy-upstream: 1` header from M3; an `error` event in the stream, whatever the status (a 200 that carries `overloaded_error` or `provider_overloaded`, for example) | upstream down |
| `Upstream` | a response from an upstream that is not `provider.upstream`; any other status that is not 2xx or 4xx | upstream fails |
| `Rejected` | HTTP 400, 401, 403, 404, 413, any other 4xx except 429, or an unknown delta type; never a response with `x-daffy-refused` | rejected |
| `Refused` | any response with the header `x-daffy-refused: 1` (fleetd's refusal, `fleetd/model-proxy.md`). Checked before the status. | refused |

- From M3, fleetd adds `x-daffy-upstream: 1` to each error that it passes
  through from OpenRouter (`fleetd/model-proxy.md`).
- A `retry-after` header sets the next wait, up to the backoff ceiling.
- A `Rejected` 400 means that agentd built a bad request, or that the
  provider refuses the context. agentd does not retry.

### Key

- M0-M2: the key comes from the env var `OPENROUTER_API_KEY`. agentd reads
  it at start and removes it from its environment, so no tool or hook
  inherits it. It is never in the definition, the log or a hook's input.
- From M3: no key. agentd reaches fleetd through the exe.dev peer
  integration, which adds its key at the edge and names the VM
  (`agentd/vm.md`, P5). fleetd's `llm` integration adds the OpenRouter
  key (O1). fleetd forwards the body byte for byte (milestones M3, test
  12). agentd does not read `OPENROUTER_API_KEY` when `provider.base_url`
  is not OpenRouter's.

## Functions

- `call(req, step_id)`: serialize, send, read the stream, return
  `Response` or `ProviderError`.
- `serialize(req, provider) -> Vec<u8>`: the request body rules above. `provider` gives `upstream` and `session_id`.
- `estimate(bytes) -> u64`: tokens for text that has no `usage` yet:
  `bytes / provider.bytes_per_token`, rounded up. `context::size()` uses it.
- `estimate_messages(messages)`, `estimate_request(req) -> u64`: the
  estimate of the JSON bytes, with each image block's `data` counted as
  empty, plus `IMAGE_TOKENS` (1600) per image block. An image costs the
  model about `w*h/750` tokens, at most about 1600 once the API scales it
  down; its base64 bytes are not tokens. Every estimate of messages or a
  request (`context::size()`, `core/compaction.md`) uses these.

## Invariants

1. `serialize` of one `Request` gives the same bytes every time.
2. Every request pins one upstream with `allow_fallbacks: false`.
3. The log stores `content` exactly as the stream gave it, including
   thinking blocks and signatures.
4. No partial response is in the log.
5. Every model `step_completed` has `usage`, with cache read and cache write
   tokens (R9).
6. No key is in the log, the definition, a hook's input, or the
   environment of a tool or hook.
7. A response from an upstream other than the one the request pins is
   never in the log as `Ok`.

## Failures

| Failure | Behavior |
|---|---|
| Stream breaks mid-response | `Transport`. The step reruns from the start. Billed tokens are lost. Accepted. |
| The whole call runs past `provider.total_timeout` | `TotalTimeout`: the provider is slow, not down. The step retries at most `limits.model_retries` times, then completes as `Error` and pauses the agent. The error and the `paused` alert name `provider.total_timeout` and say whether the stream had started, so the operator raises the timeout or looks at the model's speed. |
| `upstream` in the response differs from `provider.upstream` | `Upstream` error: the response is not used, and the call retries. Thinking signatures from another upstream can fail later, so agentd never accepts one. A response with no `upstream` is accepted. The response names the upstream by display name (`message.provider`, for example `Amazon Bedrock`); it matches the slug when its kebab-case form is the slug's provider part or its first words (`Google` for `google-vertex`). |
| `cache_read_tokens` is 0 when the prefix did not change | Not an error. The dashboard shows the hit rate (R9). |
| Response has a block type agentd does not know | Kept as raw JSON, and sent back unchanged in the tail. |
| `max_tokens` cuts a `tool_use` | The incomplete block is removed. The model gets the `system` item. The API accepts the changed message with thinking on (`decisions.md`, Q2). |

## Tests

- Given one `Request`, then `serialize` gives identical bytes in two runs.
- Given a `Request`, then the body has `cache_control` only on the three
  breakpoint blocks, each with `ttl` from `cache_ttl`.
- Given a recorded stream with thinking and `tool_use`, then the joined
  `content` equals the recorded final message, signatures included.
- Given a stream that stops after 3 deltas, then the result is
  `Transport`, and the log has no output for the step.
- Given HTTP 529 then 200, then the step completes `Ok` with attempt 1.
- Given a 200 whose stream is one `error` event of type `overloaded_error`
  (`provider_overloaded`), then the result is `Upstream`, class upstream
  down.
- Given a response from an upstream other than `provider.upstream`, then
  the class is upstream fails.
- Given HTTP 400, then the step is `Error` with no retry, and the agent is
  paused.
- Given `retry-after: 7`, then the next try is not before 7 s.
- Given a response with `stop_reason = max_tokens` and an incomplete
  `tool_use`, then the logged content has no `tool_use`, and the next
  envelope has the `system` item.
- Given a recorded response that `max_tokens` cut in a `tool_use`, with
  thinking on, when the next request includes the changed message, then
  the provider accepts it.
- Given a `Replay` provider and a request with one changed byte, then the
  test fails with a diff.
- Given a `Replay` provider and a request that differs from the recording
  only in the identity text, then the test goes on and prints a note; with
  one more changed byte elsewhere, it fails with a diff.
- Given a recording made in one temp directory, when the test runs in
  another, then `Replay` matches.
- Given `OPENROUTER_API_KEY` set, then no event contains its value, and a
  `bash` step that runs `env` does not print it.
- Given a response with a `redacted_thinking` block, then the log keeps it,
  and the next request holds it byte for byte.
- Given a response whose `upstream` is not `provider.upstream`, then the
  step does not complete with it, and the call retries.
- Given a tail with a tool output that has a PNG image, then its
  `tool_result` `content` is a text block, then an image block with
  `media_type` `image/png` and the base64 of the blob's bytes; a tool
  output with no image has a `content` string.
- Given messages with one image of 3 MB, then `estimate_messages` is the
  estimate of the messages with `data` empty, plus 1600.
- Given a stream that sends `ping` events past `provider.total_timeout`,
  then the result is `TotalTimeout` with phase `Streaming` and class upstream
  fails; given a stream that sends nothing before it, then the result is
  `TotalTimeout` with phase `NoResponse`.
- M0 live run: the response metadata names `provider.upstream`, and a second
  request with the same prefix has `cache_read_tokens > 0`.

## Config

| field | default | meaning |
|---|---|---|
| `provider.base_url` | `https://openrouter.ai/api/v1` in M0-M2. From M3, `https://fleetd.int.exe.xyz/v1`. | where requests go |
| `provider.upstream` | none, required | the one OpenRouter provider slug, for example `anthropic` |
| `provider.session_id` | `daffy-<agent>` | OpenRouter session key |
| `provider.connect_timeout` | `10s` | time to connect |
| `provider.idle_timeout` | `120s` | time with no stream event |
| `provider.total_timeout` | `15m` | time for the whole stream |
| `provider.bytes_per_token` | 3 | estimate for text with no `usage` |

`model`, `thinking`, `reasoning`, `max_tokens` and `cache_ttl` are in `core/context.md`.
Retry limits are in `core/step.md`.

## Not in scope

- What the request holds: `core/context.md`.
- fleetd's side of the model path: budgets, kill switch, refusal format:
  `fleetd/model-proxy.md`.
- Other upstreams and the OpenAI shape (O1, O2).
- Batch API and token-count API calls.

The M0 live run confirmed that `/messages` honors the pin and
`session_id` (`decisions.md`, Q1).
