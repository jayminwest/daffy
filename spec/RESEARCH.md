# Research: exe.dev and pi (2026-10-25)

Temporary. Delete this file when its findings are in `human-spec.md` or
`spec/`. "Inference" marks a conclusion that the sources do not state.

## What needs an answer

Only these items are real choices:

- **A. fleetd vs exe.dev (items 1-4, 12).** How much of fleetd moves to
  exe.dev integrations? Options: (a) use exe.dev for Slack, model keys and
  tool credentials, and keep fleetd for budgets, definitions, replicas and
  the dashboard; (b) keep our own proxy and gateway to avoid lock-in to
  exe.dev. This answer also decides item 4 (codemode idempotency in the
  agent or in the gateway) and item 12 (OpenRouter or a direct provider).
- **B. Compaction call (item 9).** Fork on the warm cache with the agent's
  model, or a standalone call with a cheaper model?
- **C. Projection tables (item 10).** Yes or no.
- **D. Poison limit (item 8).** 3 or 5.

All other items are findings or requirements. They go into the spec unless
you object to one.

<human>
A. I think we should lean on exe.dev heavily for MVP. Eventually, I'd like to
not rely on it entirely but if they've already built these things out and we can
just plug into them I'm fine using them to get started. 

B. Fork on the warm cache with the agent's model. No cheaper model

C. Yes

D. 3 works
</human>

## Spec decisions this research reopens

1. **Slack path (T3).** exe.dev's Slack Bot integration keeps tokens off the
   VM, and the VM receives events over an outbound Socket Mode WebSocket. So
   each agentd can hold its own Slack connection with no credential. The
   current spec routes Slack through fleetd. Limit: 10 Socket Mode connections
   per Slack app.
2. **Model proxy.** exe.dev's `llm` integration already keeps model keys off
   every VM. fleetd only needs to proxy model calls for budgets, kill switches
   and token accounting.
3. **Tool gateway.** exe.dev's HTTP Proxy integration injects secrets at the
   edge. It can replace the credential half of our gateway. The idempotency
   half (`step_id:n`) still needs an owner.
4. **Who owns codemode idempotency.** pi durable journals each nested call's
   result in the agent's own storage and replays the script deterministically.
   The gateway then does not need to store anything. This approach fits
   better if exe.dev proxies replace our gateway. See "pi durable: codemode".
5. **NixOS.** NixOS works as the OS, including rebuilds across restarts.
   See "Spike: NixOS on exe.dev". The image must boot from the system
   profile, not from a fixed store path.
6. **Agent identity between VMs.** exe.dev's VM-to-VM integration adds an
   `X-Exedev-Source-Vm` header that the caller cannot forge.
7. **Dashboard auth.** HTTP on a VM is private by default. "Login with exe"
   gives the dashboard its auth.
8. **Poison limit.** pi durable parks a task after 5 crash restarts. Our
   proposal is 3.
9. **Compaction cache trade-off.** pi summarizes in a standalone call, which
   breaks the prompt cache but can use a cheaper model. Daffy forks on the
   warm cache, which keeps the cache but uses the agent's own model. Record
   the choice in `spec/core/compaction.md`.
10. **Projection tables.** **PROPOSED**: keep the log as the source of truth,
    and add tables derived from it (`steps`, `inbox`, `timers`,
    `state_versions`). Write each one in the same transaction as its event.
    Any of them can be rebuilt from the log. See "Storage: pi durable vs
    Daffy".
11. **Hot-reloaded tools break the cache.** Any change to the tool list, its
    order or a schema changes the request prefix and re-bills the whole
    context. Tool changes must be additive and deferred: announce a new tool
    in the tail, as Anthropic `tool_reference` does. Serialize tools
    deterministically. A full tool-list change is a compaction-level event.
12. **OpenRouter routing and cache hits.** If OpenRouter routes one model
    across several upstream providers, cache hits become random. Pin the
    upstream and send a stable session key, or use exe.dev's `llm` gateway
    direct to Anthropic. Not checked against OpenRouter docs.
13. **fleetd model proxy forwards bytes unchanged.** It must keep
    `cache_control` and record cache read/write tokens per call.
14. **Cache retention for idle agents.** Most wakes come after the 5-minute
    TTL. Choose a retention policy (1 hour where available) and compact
    before idle so that the cold rewrite is small.
15. **Atomic state.md writes.** A crash between the file write and
    `step_completed` leaves the file and the log out of sync. pi durable
    commits documents in the same transaction as the transcript. Daffy needs
    the same guarantee: the `state_versions` row commits with the step, and
    startup compares the file hash to the last version.
16. **Two writers after a VM clone.** exe.dev `cp` clones a whole disk. A
    clone is a second agentd with the same log. fleetd needs an epoch or
    lease per agent and must reject a replica stream from a stale epoch.
17. **Recovery reuses logged hook verdicts.** pi durable stores hook
    decisions in a memo, "first write wins". On rerun, use the logged
    verdict. Do not call the hook again.
18. **Gate the inbox during recovery.** Accept no inbox delivery until
    `recover()` and any projection rebuild finish.
19. **Inbox dedupe commits with its effect.** The dedupe receipt and the
    `inbox_received` event go in one transaction.
20. **Generated text stays out of recall.** pi's search subagent cannot
    search its own output, to stop "generated search results from becoming
    evidence". Mark compaction summaries and handoffs so that `search` can
    exclude them or label them.
21. **Model switch is a tested path.** Months-long agents outlive models.
    Thinking blocks and signatures are tied to one model. Treat a model
    switch as a compaction and test replay on a different model.

## exe.dev

Source index: https://exe.dev/llms.txt. Raw pages are in the session
scratchpad, not in this repo.

| Topic | Finding | Source |
|---|---|---|
| API | The SSH CLI (`ssh exe.dev new\|ls\|rm\|restart\|pause\|resume\|cp\|resize\|tag --json`), also as `POST https://exe.dev/exec`. 30 s timeout, 64 KB body, no stdin. Bearer tokens signed with an SSH key, with `exp`, `nbf`, a `cmds` allowlist and `ctx`. The API can also run commands inside a VM. No stop/start: `pause` snapshots RAM, `resume` restores it. | docs/api.md, docs/https-api.md, docs/https-api-run-on-vm.md |
| Images | Container image boot, `exeuntu` by default. `--image=` takes any image. The kernel is fixed. `--setup-script` runs once at first boot. `--env`. Nix and NixOS are not documented. | docs/customization.md, docs/faq/how-exedev-works.md |
| Slack Bot | You bring your own Slack app. exe.dev stores the `xoxb` and `xapp` tokens. The VM calls `https://<name>.int.exe.xyz/api/<method>` and the edge injects the token. Inbound: the VM calls `apps.connections.open`, gets a single-use `wss://` URL and opens an outbound WebSocket. Attach to a VM, a tag or `auto:all`. One bot per VM is not stated. | docs/integrations-slack-bot.md |
| Slack (send-only) | Webhook stored by exe.dev, 5 messages/min per user. | docs/integrations-slack.md |
| Discord Bot | REST only, no push events. You poll. | docs/integrations-discord-bot.md |
| LLM | Default `llm` integration on all VMs at `https://llm.int.exe.xyz`. OpenAI and Anthropic API shapes, `/v1/models`. Backends: exe.dev credits, your own key (stored off-VM), ChatGPT subscription, workload identity, custom endpoint. The VM never sees the key. | docs/integrations-llm.md, docs/shelley/llm-gateway.md |
| HTTP | `https://<vm>.exe.xyz`, managed TLS, private by default (exe.dev login). Ports 3000-9999 proxied. One port can be public. Shares: Web or Root, to a person, the team or a link. VM-scoped bearer tokens for scripts. The proxy passes `X-ExeDev-UserID`, `X-ExeDev-Email`, `X-ExeDev-Token-Ctx`. | docs/proxy.md, docs/sharing.md, docs/https-tokens-for-vms.md |
| VM-to-VM | No private network. Options: Tailscale, SSH with registered keys, or the VM-to-VM integration (HTTPS to `<name>.int.exe.xyz`, unforgeable `X-Exedev-Source-Vm`). Team admins can SSH into any team VM. | docs/faq/cross-vm-networking.md, docs/integrations-vm-to-vm.md, docs/vm-scoped-ssh-keys.md |
| Triggers | Inbound email to `*@<vm>.exe.xyz` goes to `~/Maildir/new`. No scheduler, cron or webhook feature. Inference: use the HTTP proxy for webhooks and our own timers. | docs/receive-email.md |
| Egress | Per VM: `all` (default) or `integrations` (no public internet, integrations still work). No domain allowlist. | docs/internet-access.md |
| Persistence | Persistent local NVMe, streamed to another server in the region. `cp` clones a disk. No documented idle sleep or user-facing backups. | docs/architecture.md, docs/serverful.md |
| Pricing | Personal: $15-155/mo for 2-16 vCPU shared by up to 50 VMs. Work: $75/mo base plus $0.105 per 2 vCPU/4 GiB unit-hour. Disk $0.08/GiB-mo. Inference: 5-20 agents fit in one pool. | exe.dev/pricing, docs/pools.md |
| Other | Shelley (web coding agent), browser terminal, mobile apps, MCP server at `https://exe.dev/mcp`, Reflection integration (VM metadata from inside the VM), HTTP Proxy and S3 integrations (secrets off-VM), GitHub and cloud workload identity, "Login with exe". | docs/integrations.md, docs/login-with-exe.md |

## Spike: NixOS on exe.dev (2026-10-25)

Method: build a NixOS system as a Docker image with Nix
(`dockerTools.buildImageWithNixDb`, `boot.isContainer = true`). Serve the
image from a registry on an exe.dev VM. Boot a second VM with
`new --image=<vm>.exe.xyz/<image>:<tag>`. The spike files are in the session
scratchpad. All spike VMs are deleted.

| Check | Result |
|---|---|
| Nix on the default image (`apt install nix-setup-systemd`, flakes) | Works. Fallback option. |
| NixOS image boots | Works. systemd is PID 1. exe.dev's init execs a `CMD` whose file name is `init`. |
| SSH as `exedev`, sudo | Works. Label `exe.dev/login-user=exedev`. |
| Network, DNS, egress | Works. The kernel `ip=` argument and exe.dev's init configure them. NixOS config: `useDHCP = false`, `resolvconf.enable = false`, `/etc/resolv.conf` = `nameserver 169.254.169.254`. |
| HTTP proxy | Works. Private by default (unauthenticated request redirects to login). |
| `nixos-rebuild switch --flake` | Works. |
| Rebuild survives restart | v1 failed: `CMD` pointed to the generation-1 store path, so a restart booted generation 1. v2 works: with `CMD = /nix/var/nix/profiles/system/init`, a restart boots generation 2. |
| Clean boot | v1: `serial-getty@hvc0` waits for a device that never appears. v2 works: with `systemd.services."serial-getty@hvc0".enable = false`, systemd reports `running`. |

Gotchas:

- Commands over SSH run under exe.dev's busybox shell (`/exe.dev/bin/sh`).
  Use `bash -lc` or set `PATH=/run/wrappers/bin:/run/current-system/sw/bin`.
- The image is about 430 MB. It needs a registry. A registry on an exe.dev VM
  works (documented pattern).
- exe.dev injects `/exe.dev/bin/exe-init` (static Go binary) and handles SSH
  itself. No sshd runs in the VM. Kernel 6.12, modules built in.

## Storage: pi durable vs Daffy

The difference is philosophical, not a missing feature. Each pi durable
table has a Daffy counterpart:

| pi durable | Daffy |
|---|---|
| `entries`, immutable, with `head` markers | `events` and the head |
| `tasks`, mutable status records | steps, from `step_started` / `step_completed` |
| `submissions`, dedupe on `requestId` | inbox `dedupe_key` |
| `documents` + `document_revisions` | `state.md` + `state_versions` |

pi durable keeps current-state tables next to immutable entries. Its spec
says that it has no event journal. Daffy makes the event log the truth and
gets the current state from it. Daffy's cost: queries like "what is in
flight" need a scan or a projection, and schema changes need upcasting.
Decision 10 above removes most of that cost.

## pi durable

`earendil-works/pi`, `packages/durable`. A TypeScript library, about 28k
lines, experimental. The normative spec is `docs/spec.md`. It is a library,
not a daemon: the host process opens storage and calls `resume()`.

| Topic | pi durable | Daffy, as specified now |
|---|---|---|
| Storage | Pluggable backends: memory, IndexedDB, SQLite, JSONL, Cloudflare Durable Object. SQLite tables: `conversations`, `entries`, `tasks`, `submissions`, `documents`, `document_revisions` (`src/storage/sqlite/migrations.ts`). Entries are immutable. No semantic event journal: agent events come from commits (spec §13). | One `events` table. The log is the journal. |
| Large results | Truncated to 2000 lines / 50 KB. bash writes full output to a temp file and returns its path. No blob store. | **OPEN** in `spec/core/log.md`. |
| Durability unit | A task phase. A phase reruns from its top after a restart. Each tool call is a task with an "effect sandwich": commit intent, do the effect, commit the outcome (spec §5.2). | A step. Same write order. |
| Recovery | Rerun only if the stored and current tool both have `replay: "safe"`. Otherwise settle with "Tool X was interrupted and may have partially run" (`src/harness/tool.ts:174-197`). No verify mode. | `rerun`, `verify`, `surface`. |
| Idempotency | Submissions dedupe on `requestId`. Nested tool calls have keys. | `step_id`, `step_id:n`. |
| Crash loops | Task parked after `restartLimit`, default 5 (README 216). | Poison limit, proposed 3. |
| Sleep and wake | `runtime.sleepUntil(until, checkpoint)`, stored as task status `sleeping`. No built-in schedule or cron. | Timers through the inbox. |
| Inbox | `pi.inbox` document per conversation: steer, followUp and write items (`src/harness/inbox.ts`). | One inbox for all inputs. |
| Busy policy | Per submit: `followUp` (default, after the run answers), `steer` (after the current tool round), `reject`. | Inject at the next step boundary. |
| Coalescing | `steeringMode` / `followUpMode`: one per turn, or all at once. | Deliver all pending items. |
| State / memory | None built in. Apps define typed documents and render them into the system prompt. Codemode has `store`/`load`. | `state.md` plus `memory`. |
| Tool removal | Not silent. A removal writes a `pi.system` entry with `toolsRemoved`. OpenAI Responses: "The following tools are no longer available. Do not call them". Anthropic: native `tool_removal` blocks. Other providers fold the change into the system prompt, possibly with no explicit notice (inference). A call to a missing tool returns "Tool X is not available". | `Revoked` outcome with the revoke time. |
| Hooks | In-process TypeScript. `beforeRequest`, `afterResponse`, `onYield`, `afterTools`, `beforeTool` (block or rewrite), `afterTool` (replace), `beforeCompact`. A hook that throws counts as a block. | External executables. Verdicts logged. |
| Multi-agent | Subagents are conversations owned by a task. Abort cascades. No identity, addressing or fleet. | Fleet layer. |
| Process | One process owns a storage. No cross-process lock (README 799). | Exclusive lock on the DB. |

Rationale quoted from pi durable:

- "Only committed state is observable."
- "There is no sleep in the middle of a phase: a phase reruns from its top
  after a restart."
- Prompt sections must be deterministic, because a change "appends a system
  delta and invalidates provider prompt caches" (spec §7.4).

### pi durable: codemode

`sandbox.start()` runs the script deterministically: virtual clock, seeded
random, UTC, results applied in order. pi durable journals each nested tool
result before the script sees it. After a restart, pi re-runs the script and
feeds it the journaled results, so finished calls do not run again. The
re-run fails if the script takes a different path, or if the sandbox
fingerprint changed. A nested call in flight at the restart follows its own
replay policy (`durable/README.md` "Code Mode", `codemode/README.md`
"Deterministic runs").

## pi agent

### Codemode

- One tool, `codemode`. Input is JavaScript, run as an async function body.
- Script globals: `tools.<name>(args)`, `text()`, `image()`, `console.*`,
  `store()`/`load()`, `searchTools()`, `describeTool()`,
  `describeNamespace()`, `models.*`.
- Only script output reaches the model. Nested calls do not.
- Tools are listed as TypeScript declarations, capped at about 3000 tokens.
  `codemode.mode: only` hides all other tools.
- Runtime: QuickJS compiled to WASM, one worker thread per run (about 20 ms
  to start). No fetch, fs, timers or modules. 256 MB memory cap, deadline,
  at most 2 workers per process.
- Credentials stay on the host. A script call runs as a nested tool call
  through the normal tool pipeline, so tool hooks still apply.
- Tool search: BM25 over name, description, schema fields and namespace text.
  Default limit 8.
- Partial failure: "calls made before a failure are not undone." No retries.
  Calls still running when the script ends are cancelled.

Sources: `coding-agent/docs/codemode.md`, `codemode/README.md`,
`coding-agent/docs/mcp.md`, `coding-agent/src/extensions/tool-search/tool.ts`.

### Compaction

Blog post: "How Compaction Works in Pi", 2026-08-13
(https://earendil.com/posts/compaction-in-pi/).

- pi treats compaction as a fallback when the context nears the window
  limit. Daffy treats compaction as the normal state.
- The summary call is standalone: its own system prompt, no conversation
  history. The post says that it "can use a different LLM model without
  incurring any unnecessary cost." The cost: the prompt cache breaks, and
  pi recomputes the kept turns once.
- The ideal summary is "a handoff briefing from one shift to the next". This
  matches Daffy's handoff.
- Plain-text summaries stay portable across models.
- Layout after compaction: system, tools, summary, recent turns, new message.
- The post does not discuss summary drift, state files or forked calls.

Earlier: Mario Zechner's 2025-11-30 post
(https://mariozechner.at/posts/2025-11-30-pi-coding-agent/) predates
compaction. It argues for a system prompt plus tools under 1000 tokens, and
for no hidden injection.

From the code (`coding-agent/docs/compaction.md`,
`src/core/compaction/compaction.ts`):

- **Trigger:** `contextTokens > contextWindow - reserveTokens` (default
  16384). Checked between turns. Overflow triggers one compact-and-retry.
  pi durable adds background compaction 32768 tokens before the threshold.
- **Kept verbatim:** about 20000 tokens (`keepRecentTokens`). A cut never
  separates a tool call from its result.
- **Summary format:** Goal, Constraints & Preferences, Progress (Done / In
  Progress / Blocked), Key Decisions, Next Steps, Critical Context.
  "Preserve exact file paths, function names, and error messages."
- **Later compactions:** merge new messages into the previous summary. This
  is summary-of-summary, the drift that Daffy's `state.md` exists to avoid.
- **Summarizer input:** text transcript, no thinking blocks, tool results
  cut to 2000 characters. Lists of read and modified files accumulate.
- **Placement:** a user message, "The conversation history before this point
  was compacted into the following summary", then the kept messages.

### Hooks

In-process TypeScript extensions with full OS permissions. No
external-executable hooks. About 30 events, including `tool_call` (block or
modify), `tool_result` (replace), `context` and `before_provider_request`
(rewrite the request), `session_before_compact` (cancel or supply a summary).
Source: `coding-agent/docs/extensions.md`.

### pi-ai (provider layer)

Unified streaming events (`text`, `thinking`, `toolcall` start/delta/end,
keyed by `contentIndex`), normalized `stopReason`, a `Usage` struct with cache
fields and cost, a faux provider for tests, and mid-transcript system messages
that change tools without breaking the cache.

Inference, worth copying for a Rust OpenRouter client:

- The event enum keyed by `contentIndex`.
- `stopReason`, including the `error` and `aborted` cases.
- `Usage` with cache read/write.
- A faux provider for deterministic tests.

## Earendil posts read

Decisions 11-21 come from these posts.

- **Pi Durable** (https://earendil.com/posts/pi-durable/): every model call,
  tool call and compaction is a task that checkpoints. Replay is opt-in per
  tool: a cut-off call "reruns if it is safe to; otherwise the model is told
  it was interrupted." App state lives in typed documents committed with the
  transcript, so "the state never disagrees with the transcript." Hook
  decisions go in a memo, first write wins. Example of an external
  idempotency key: `payment-${task.id}` sent to the bank. Daffy has the same
  concept (`step_id`).
- **Pi Durable on Cloudflare**
  (https://earendil.com/posts/pi-durable-on-cloudflare/): one session per
  Durable Object. Many deadlines map onto one alarm. The handler
  "recalculates everything from the stored tasks." Alarms run at least once,
  so handlers are idempotent. Clients resend unconfirmed input with the same
  request ID. Events wait until initialization finishes.
- **Prompt Caching In Agents** (https://earendil.com/posts/prompt-caching/):
  the cache is prefix-addressed. "If a token changes in the middle,
  everything after that token is a different continuation." Invalidators:
  tool changes, model or provider switch, compaction, reasoning-level
  changes, dynamic system prompts, provider routing. Default Anthropic TTL
  is 5 minutes, and longer retention is "only a request." Break-even for
  pruning: rewrite cost ≈ surviving tokens × (uncached − cached price),
  savings per turn ≈ pruned tokens × cached price.
- **The Session You Cannot Take With You**
  (https://earendil.com/posts/session-portability/): five tests: inspection,
  export, replay, audit, deletion. Rules include "The local event log is
  canonical" and "No opaque item is the sole carrier of meaning." Avoid
  provider-stored state (`previous_response_id`, use `store: false`) and
  opaque compaction. Daffy matches: local log, readable state.md and
  handoff. Gap: the deletion test needs a way to delete fleetd replicas and
  provider-side logs.

### Still to read

Index: https://earendil.com/posts/. Relevance judged from titles only.

- "You Said No MCP!", 2026-09-29: https://earendil.com/posts/you-said-no-mcp/
- Pi 1.0, 2026-10-01: https://earendil.com/posts/pi-1-0/
- What is a Harness?, 2026-08-20: https://earendil.com/posts/what-is-a-harness/

## Prior local work (context only)

Earlier operator projects. None of them work well enough to copy. Daffy
replaces them. Read for context, not as designs to follow.

- a durable-agent setup on pi
- the state files of the operator's assistant
- a breadcrumb memory system
