# Decisions

One line per decision, with the reason. Agents do not reopen these. To
change one, the operator edits this file.

"Lands in" names the spec file that must carry the detail. A file that does
not exist yet must include the decision when someone writes it.

## From research (2026-10-25)

Source: `RESEARCH.md`.

| # | Decision | Reason | Lands in |
|---|---|---|---|
| R1 | MVP uses exe.dev integrations for Slack, model keys and tool credentials. fleetd keeps budgets, kill switches, definitions, log replicas and the dashboard. | exe.dev already keeps these credentials off the VM. Leaving exe.dev later is a goal, not an MVP need. | fleetd/*, agentd/channels/slack |
| R2 | Superseded by P11. Each agentd holds its own Slack connection through the exe.dev Slack Bot integration. | No token on the VM, and no relay in fleetd. Limit: 10 Socket Mode connections per Slack app. | agentd/channels/slack (new) |
| R3 | Codemode records each nested call's result in the agent's log and replays the script deterministically after a crash. | The exe.dev proxy stores nothing, so the agent must own idempotency. | fleetd/gateway → core/codemode (new) |
| R4 | Compaction forks on the warm cache with the agent's own model. No cheaper model. | The fork sees the full context verbatim, which gives better state edits. | core/compaction |
| R5 | Projection tables derived from the log, written in the same transaction. | Common queries without a log scan. The log stays the truth. | core/log |
| R6 | Poison limit default 3. | Fewer crash cycles before the operator hears about it. | core/step |
| R7 | NixOS is the agent VM OS. The image boots `/nix/var/nix/profiles/system/init`. | The spike showed that NixOS works on exe.dev. A fixed store path boots an old generation after restart. | agentd/vm (new) |
| R8 | The tools array changes only at a compaction. Changes to the enabled tools are announced in the tail. Refined by O17. | Any change to the tools array re-bills the whole context. | core/tools, core/context |
| R9 | The model path keeps the cache: one upstream provider per agent, a stable session key, request bytes forwarded unchanged, cache tokens recorded per call. | Provider routing and payload rewrites make cache hits random. | fleetd/model-proxy, core/provider (new) |
| R10 | An explicit cache retention policy per agent (1 hour where available). Compact before a known idle period. | Most wakes come after the 5-minute TTL. | core/context, core/compaction |
| R11 | A `state.md` write commits its `state_versions` row with the step. Startup compares the file hash to the last version. | A crash must not leave the file and the log out of sync. | core/state, agentd/files |
| R12 | fleetd keeps an epoch per agent and rejects a replica stream from a stale epoch. | `exe.dev cp` can clone an agent's disk, giving two writers. | agentd/replication, fleetd/supervision |
| R13 | Recovery reuses logged hook verdicts. | A hook runs at most once per step. | core/step (done), core/hooks |
| R14 | No inbox delivery until recovery and projection rebuild finish. | The model must not act on a half-recovered state. | agentd/startup, core/inbox |
| R15 | The inbox dedupe receipt commits with `inbox_received`. | Each input takes effect once. | core/inbox |
| R16 | Compaction summaries and handoffs are marked as generated. `search` excludes or labels them. | Generated text must not become evidence. | core/state, core/log |
| R17 | A model switch is a compaction, and it has a test. | Agents outlive models. Thinking blocks are tied to one model. | core/compaction, milestones |

## Build and deploy (2026-10-25)

| # | Decision | Reason | Lands in |
|---|---|---|---|
| B1 | M0-M3: develop and run Daffy on the operator's laptop. | The exe.dev pool (2 vCPU / 4 GB shared) stays free for fleetd and agents. A Rust build can take most of the pool. | milestones |
| B2 | From M3: GitHub Actions builds the x86_64-linux binaries and the NixOS system image. VMs pull the result. VMs do not compile Rust or evaluate nixpkgs. | The laptop is macOS. CI is the single verify gate in the scaffold standard. No build load on the pool. | milestones, agentd/vm (new) |
| B3 | Move development onto exe.dev after M3. | Operator decision. Plan pool capacity before the move. | milestones |

## Operator (2026-10-25)

| # | Decision | Reason | Lands in |
|---|---|---|---|
| O1 | OpenRouter is the only upstream model provider. M0-M2: agentd calls OpenRouter with a local key. From M3: agentd → fleetd model proxy → exe.dev `llm` integration → OpenRouter. Only fleetd's VM has the `llm` integration. Each agent pins one OpenRouter upstream with no fallback (R9). Later: fleetd holds the key and calls OpenRouter directly. | fleetd enforces budgets, kill switches and scoped keys on each call (R1). No VM holds a key. agentd only knows fleetd, so the later change is internal to fleetd. | milestones, core/provider (new), fleetd/model-proxy |
| O2 | agentd uses the Anthropic API shape on OpenRouter, not the OpenAI shape. | Explicit cache breakpoints (R9). | core/provider (new) |
| O3 | Everything that can be configurable is a definition field with a default. Each spec file lists its fields in a "Config" section. | Standing project rule. | every spec file |
| O4 | A binary refuses to start on a `(kind, v)` it cannot read. A new `(kind, v)` ships in two releases: read first, write next (O13). | An old binary that skips events renders a different context. | core/log |
| O5 | A corrupt DB stops agentd. From M3 the operator starts a restore from the fleetd replica. Never automatic. | A corrupt disk can also be a cloned disk (R12). | core/log, agentd/replication |
| O6 | Tool output and inbox bodies share one cap. Large tool output lives in `blobs` only while the tail refers to it. | Exact rebuild of the tail without keeping every file read forever. | core/log, core/inbox |
| O7 | Envelopes have an item cap and a size cap. The rest go at the next boundary. | A runaway sender cannot fill the context. | core/inbox |
| O8 | From M3, background tools are systemd units named by `step_id`, and they survive agentd restarts. | Deploys use the crash path and must not kill running jobs. | core/step, core/inbox, milestones |
| O9 | Default effect policies for built-in tools as in `core/step.md`. The model cannot override a policy per call. | A model that claims that a command is safe is not a guarantee. | core/step → core/tools |
| O10 | Failed calls to fleetd: unreachable → retry with no limit, not a crash. Refusal → `Blocked`, pause. Upstream failure → bounded retry, then pause and alert. Overload and 5xx upstream failures: O26. | An outage is not a crash, and a refusal is a decision. | core/step, fleetd/model-proxy |
| O11 | Every medium for messages is a channel adapter behind one contract. The model has one `send` tool with an address. `operator` is an address that the definition resolves. | Slack is the primary medium, not the only one. A new medium must not change the tools array. | core/channels, core/inbox, core/tools |
| O12 | An error that the model sees names the fix and lists the valid values. A missing setting fails loudly. It does not fall back to a silent default. | A model that sees the correct way at the failure learns it, and the log keeps the lesson. | README, every spec file |
| O13 | Schema rollout in two releases ("expand, then contract"). CI runs binary N on a log that N+1 wrote. | A rollback, or a boot of an older NixOS generation, must not stop every start with exit 6. | core/log |
| O14 | From M3, tools run as a separate unprivileged user. The agentd user owns `<data>`, the definition, the hooks and the socket. The socket checks the peer uid. M0-M2: accepted risk on the laptop. | One uid lets an injected message change the definition, the log or the pause. | agentd/vm (new), agentd/channels/cli, README |
| O15 | Every inbound item has a `sender` from the medium. Per-channel `allow_from` for inbound. `send` reaches only `operator`, `channels.send_to` and delivered sources. From M3, fleetd stamps agent senders and decides which agent may message which. | Many agents and people in one Slack conversation. Limits prompt injection and data leaks. | core/inbox, core/channels, fleetd/messaging |
| O16 | `daffy purge` removes a secret from events before the head and from the search index, and the replica applies it. M3. | A pasted secret must not stay in the log forever. | core/log, agentd/replication |
| O17 | The tools array is every tool of the binary. `tools.enabled` is the permit check only. | A change to the enabled tools never re-bills the cache. No toolset hash or tool-added compaction. | core/tools, core/context |
| O18 | Compaction moves items to the archive with `<archive>` blocks in the fork's final message, not with compaction-only tools (differs from human-spec). | Extra tools would change the tools array and break the warm cache of the fork (R4, R8). | core/compaction |
| O19 | Text that the model sees is rendered once and stored in its event: the envelope, each `tool_result`, the prefix in `compaction_completed`. Responses are stored as raw JSON, unknown block types included. | A deploy or a tz data update must not change old request bytes. | core/context, core/inbox, core/step, core/provider |
| O20 | `daffy compact --emergency` moves the head with no fork and a fixed handoff. | The only escape from a context that the provider rejects every time. | core/compaction, agentd/channels/cli |
| O21 | Only `agentd init` makes an agent. A missing DB exits with 3. | A deleted DB must not turn into a blank agent with the same name. | agentd/startup |
| O22 | Idempotency keys are `<agent>/<epoch>/<step_id>`. | A restore resets `seq`. Keys must not repeat across agents or restores. | core/step, fleetd/gateway |
| O23 | A response from an upstream other than the pinned one is an `Upstream` error. | Signatures from another upstream can fail later. | core/provider |
| O24 | fleetd checks each model request against the agent's definition (model, upstream pin, `max_tokens`) and rejects a mismatch. Replication and definition fetch use a credential other than the model key. | A stolen scoped key must not bypass hooks and the log. | fleetd/model-proxy, fleetd/supervision |
| O25 | Kill harness: 1000 kills nightly. 50 kills on every commit. | The full run is too slow for every commit. | milestones |
| O26 | A provider outage delays an agent and never needs an operator. Overload and 5xx answers from the upstream (429, 500, 502-504, 529, a stream `error` event even in a 200) are a class of their own, upstream down: retry at the backoff ceiling with no limit, jitter, one `upstream_down` alert per outage after `limits.upstream_wait`, no pause. fleetd folds the agents' alerts into one `provider_down` push per upstream outage and acks it when the upstream answers. Only answers that waiting does not fix (another upstream than the pin, an unknown status) keep the bounded `limits.model_retries` and the pause. Amends O10. Accepted 2026-12-08 (the operator; daffy-1de556). | Bedrock overloaded Opus for 7 minutes on 2026-12-07; five retries cover about 30 s, so two steward agents and daffy-pm paused and waited for a person. A retry is its own probe: no paused state, no resume path, and an overloaded answer bills no output (fleetd records any usage it carries). Pause and probe (rejected): the same wait, plus a pause that looks like it needs the operator. | core/step, core/provider, core/log, fleetd/model-proxy, fleetd/supervision, fleetd/dashboard |
| O27 | No second upstream for a model now. Each agent keeps one pin with no fallback (R9, O23). Accepted 2026-12-08 (the operator; daffy-1de556). | A switch breaks the thinking signatures in the tail and rewrites the whole cached prefix (about USD 2-3 for one Opus context of 150k tokens, and again on the way back), while today's outages last minutes, inside O26's wait. If an outage passes an hour, or three a month pass `supervision.provider_down_after`, revisit with a switch only at a compaction, when the new context holds no thinking blocks of the old upstream. | core/provider |

## M0 live run (2026-10-26)

Closes Q1 and Q2 (`open.md`). Model `anthropic/claude-haiku-4.5`.

| # | Decision | Reason | Lands in |
|---|---|---|---|
| Q1 | `/messages` honors `provider.order` with `allow_fallbacks: false`, and `session_id`. Keep `order`; do not switch to `provider.only`. | Live: `order: ["amazon-bedrock"]` was served by `Amazon Bedrock`, `["google-vertex"]` by `Google`. `["anthropic"]` (blocked for this account) gave 404 with "Filter by Fallback removed" for every other endpoint. A second request with the same 7659-token prefix had `cache_read_input_tokens = 7659`. The generation record had `session_id = daffy-q1`. | core/provider |
| Q2 | Removing a `tool_use` that `max_tokens` cut, with thinking on, is accepted. The fallback (keep the block with input `{}` and a `tool_result` error) is not needed. | Recorded test `crates/daffy/fixtures/cut_tool_use_thinking`: response 1 stopped at `max_tokens` (1400 output tokens, thinking budget 1024) and kept only its thinking block. Request 2 sent that message and got `end_turn`. | core/provider |

## M3 planning (2026-10-26)

Closes Q3. The M3 spec files close Q4.

| # | Decision | Reason | Lands in |
|---|---|---|---|
| P1 | Milestone order stays M3, M4, M5, M6. | Operator preference. | milestones |
| P2 | The dashboard is server-rendered by fleetd (axum, HTML, SSE), with minimal JS and a small charting library. Every view updates live: no reload to see new events. | Fast, light infra UI. Live state is the main feature. | fleetd/dashboard (M4) |
| P3 | Development moves to exe.dev right after M3, on the default pool. Grow the pool only on need. | Operator decision (B3, Q3). | milestones |
| P4 | Images on GHCR, pulled with `--registry-auth` at `new`. | Operator: no preference. No registry VM to run. | agentd/vm |
| P5 | agentd reaches fleetd through an exe.dev peer integration. fleetd knows the agent from `X-Exedev-Source-Vm`. No fleetd credential on the VM. | The edge holds the key and sets an unforgeable caller name. | agentd/vm, fleetd/model-proxy, fleetd/supervision |
| P6 | Tool uid isolation on the VM: processes and file tools through `daffy-tool-exec` (the one program with `CAP_SETUID`, which drops only to `agent`; agentd has no capability that changes a uid), background jobs `systemd-run --uid` from a root unit with their output in root's directory, and an nftables rule that lets only root and agentd reach integration hosts. | O14 for every tool, including in-process file tools. A tool must not reach Slack or fleetd past the log. | agentd/vm |
| P7 | System closures ship as GitHub prereleases `build-<sha12>`. VMs download them through a read-only exe.dev GitHub integration. Closes Q5. | No bucket or cache service to run. The repo is already the source. | agentd/vm |
| P8 | VM tests: uid, network and unit behavior are NixOS VM tests in CI on each commit. Tests that need exe.dev run in `cargo xtask vm-live` after CI on `main`. Both count as "done when" proof for M3 (refines milestone rule 1). | macOS cannot run NixOS tests, and the local gate (pre-push) must not need exe.dev. | agentd/vm, milestones |
| P9 | The `daffy-exe-api` token has `cmds = ["ls", "ssh"]`: every VM of the account. A per-agent `ssh <vm>` list is post-MVP. | Operator: nothing consequential runs yet, and one token is simpler to manage. | fleetd/supervision |
| P10 | `notify` is attached to `tag:daffy-fleet` only. fleetd alerts go through it. No alerts while the fleet VM is down (watcher is post-MVP). | Operator decision. | fleetd/supervision, agentd/vm |
| P11 | Slack uses the Events API through fleetd, not Socket Mode. Supersedes R2. fleetd creates each agent's Slack app with the App Manifest API; the operator clicks one install link per agent; fleetd stores the bot token as the exe.dev integration `slack-<agent>`. Inbound events reach one public fleetd endpoint, which checks each app's signing secret and routes the event to the agent's inbox. Outbound: agentd posts through its own integration. The `daffy-exe-api` token adds `integrations add` to P9's cmds. | Socket Mode needs an app-level token per app, which Slack lets only a person make, by hand. One command and one click per agent. fleetd becomes the inbound hub, so a later non-Slack adapter uses the same path. Cost: Slack secrets on the fleet VM, a public port, and inbound Slack waits for fleetd (Slack retries about 1 h). | agentd/channels/slack, fleetd/slack (new), agentd/vm |
| P12 | Agents talk to each other through Slack in M3. Every adapter that carries agent-to-agent messages must let the operator see them; for Slack, `send` posts only to a conversation that has the operator as a member. `fleetd/messaging.md` (the `agent` adapter) moves after M3. No loop guard until a loop happens; the budget is the backstop. | Operator: direct and visible comms like human coworkers, without over-indexing on Slack. | core/channels, agentd/channels/slack, milestones |

## Slack DMs and rooms (2026-10-27)

| # | Decision | Reason | Lands in |
|---|---|---|---|
| S1 | 1:1 DMs are the main place to work with an agent. The manifest turns on the Messages tab. `daffy slack add` on a registered app updates its manifest. | Operator: DMs are where the interactions happen. Before this, Slack refused DMs to the bots. | fleetd/slack |
| S2 | Every conversation or group DM that a bot is in is a room. The definition has no list: an invite opts the bot in. | Operator: as many rooms as wanted, and nothing to keep in sync. | fleetd/slack |
| S3 | A top-level room message that does not address the agent reaches it as an ambient item: `Defer`, no wake. Mentions, broadcasts, DMs and threads the agent is in wake it, as before. Threads it is not in do not reach it. | Operator: rooms are for fleet-wide updates; the top level does not notify an agent unless it is tagged. | fleetd/slack, core/inbox |
| S4 | `channels.ambient_wake` (default `off`) adds one debounced wake after a burst of ambient items. | Operator: an experiment; turn it on per agent to see how it feels. | core/inbox |
| S5 | The model chooses thread or top level: the conversation of a delivered source is an allowed address. P12 visibility still applies. | Operator: the agent decides how to reply. | core/channels, agentd/channels/slack |
| S6 | Rooms get no loop guard. The budget is the backstop, as in P12. | Operator: an experiment. | none |

## M5 planning (2026-10-27)

| # | Decision | Reason | Lands in |
|---|---|---|---|
| G1 | The gateway records each call by its key `<agent>/<epoch>/<step_id>/<n>` in `fleet.db` and answers a repeated key from that record, with no second backend call. The agent's log still journals each call and its result (R3). Refines R3: the gateway now stores results. | R3 alone repeats the call in flight at a crash: fleetd got it, the agent never logged the answer. M5 test 1 needs each call once. | fleetd/gateway, core/codemode |
| G2 | Scripts run in QuickJS (`rquickjs`): deterministic clock and random, results in call order, no IO. | Same choice as pi. Small, embeddable, and a replay must take the same path. | core/codemode |
| G3 | The script runs in a child process (`agentd codemode`) as the tool user, through `daffy-tool-exec`. agentd sends, logs and answers every call. | The model writes the script, so a runtime flaw must not reach `<data>` (O14, P6). Also keeps a runaway script out of agentd's memory. | core/codemode, agentd/vm |
| G4 | M5 has one real backend: an MCP server over Streamable HTTP behind an exe.dev `http-proxy` integration that holds its credential. | Operator: a real backend now. MCP is what tool servers speak; the integration keeps the credential off every VM (R1). | fleetd/gateway |
| G5 | Backends, the catalog and grants live in `fleet.db`, changed with `daffy tools` and from the dashboard in M5. The definition has no grant field. | Operator. Grants change at any step boundary, without a definition version. | fleetd/gateway, fleetd/dashboard |
| G6 | `search_tools` is a top-level tool. It shows the whole catalog, each entry marked granted, not granted (with the grant command) or revoked. | Operator: the agent can see that a tool exists and ask for it. Top-level, so the model reads schemas before it writes a script. | core/codemode, core/tools |
| G7 | A nested call runs no hook. Hooks see the `codemode` step's script and output. The grant is the control per call. | A hook per call would multiply hook runs and verdicts per step (R13) for no new control. | core/codemode, core/hooks |
| G8 | `codemode` and `search_tools` are in the default `tools.enabled`. | Operator. With no grant they reach nothing, and the agent can find tools to ask for. They are in the tools array either way (O17). | core/tools, core/codemode |

## M6 planning (2026-10-28)

| # | Decision | Reason | Lands in |
|---|---|---|---|
| D1 | Agents reach git repos through exe.dev `github` integrations: one per agent and repo, attached to the agent's VM, without `--act-as-user`. | Operator: agents that cannot use a git repo miss their point. exe.dev holds the GitHub App token, so no VM holds a credential (R1), and a push shows as the bot, not the operator. | agentd/git, agentd/vm |
| D2 | The tool user's git reaches the integration only through a loopback relay that runs as `daffy`, forwards only git's smart HTTP requests, and sets `Host` itself. P6's nftables rule does not change. | exe.dev routes integrations by `Host`, not SNI, and every integration host is `169.254.169.254:443` (checked live 2026-10-28: SNI `github`, `Host: fleetd` reached fleetd). No IP, port or SNI rule can open GitHub alone. | agentd/git |
| D3 | The GitHub API (issues, pull requests, reviews) stays in the gateway: `codemode` and grants. The relay carries git only, and there is no `gh` on the VM. | Each API write is granted and recorded per call (G1). A git push is a `bash` step in the log, and GitHub rulesets limit it. | agentd/git, agents/pm |
| D4 | A GitHub ruleset on `main` refuses pushes from the exe.dev app. Agents push `agent/<agent>/*` branches and open pull requests. The operator merges, and so can `daffy-pm` (M1-M3). | Operator (2026-10-28). An agent's change reaches `main` only through review and CI. The ruleset is on GitHub, out of the agent's reach. | agentd/git, agents/pm |
| D5 | The PM agent's operator channel is a Slack DM: `operator.address = "slack:@<operator.slack>"`. | Operator (2026-10-28). S1: DMs are where the work happens. | agents/pm |
| D6 | The PM agent's definition is `agents/pm.toml` in the repo. The operator pushes it to fleetd with `daffy def push`; fleetd's version wins at run time. | Operator (2026-10-28). The definition is reviewed like code, and the agent can propose a change to it only as a pull request. | agents/pm |
| D7 | M6's live clock (the 7 nights, the 30 days) starts after M5's sign-off. The spec and the gate tests come first. | Operator (2026-10-28): a deploy that restarts the PM agent mid-streak must not reset the clock. | milestones |
| D8 | ~~The PM agent runs on Opus: `model = "anthropic/claude-opus-5.5"`.~~ Superseded by D12 (2026-12-09). | Operator (2026-10-28). It plans, checks milestones and keeps the roadmap over weeks: the most capable model. | agents/pm |
| D9 | The PM agent's budget is `limits.daily_cost = "50"`: USD 50 per rolling 24 h. | Operator (2026-10-28; raised from 20 to 50 on 2026-10-30). Opus is the costliest model; the budget bounds a runaway day, and fleetd pauses the agent at it (`fleetd/model-proxy.md`). | agents/pm |
| D10 | The PM agent's nightly check is at 22:00 in its `timezone`, every day (`repeat = "1d"`). | Operator (2026-10-28). One check a night, after the day's work. | agents/pm |

## M6 live run (2026-10-28)

Closes "Two github integrations, one repo" (`open.md`).

| # | Decision | Reason | Lands in |
|---|---|---|---|
| D11 | `daffy-builds` stays on `tag:daffy-agent`. A VM with both it (`--readonly`) and `github-<agent>` (read-write) for one repo pushes through `github.int.exe.xyz` as the read-write one. `daffy.git.upstream` stays the aggregate host. | Live on `daffy-pm` (build `56ed9cc195c3`), `vm-live --only git-ls-remote,git-push,git-main-refused --write --github-repo jayminwest/daffy`: 3 passed. As uid `agent`, a branch `agent/daffy-pm/live-<run>` was pushed through the relay and deleted, both by `exe-dev-github-integration[bot]`; a push to `main` was refused by the D4 ruleset (`GH013`, "Cannot update this protected ref"), and `main` did not move. | agentd/git |

## R1 design: subagents and subsessions (2026-10-29)

Source: `human/subagents.md` and the operator's review of it. Seed
daffy-2ac7. A19-A24 close Q3-Q8 of that day.

| # | Decision | Reason | Lands in |
|---|---|---|---|
| A1 | An agent can start two kinds of child: a subagent (durable) and a subsession (one task). A child has one `parent`. | Operator. Delegation keeps each context on one role; a parent that also does the low-level work gets sloppy. | README glossary, R1 milestone |
| A2 | One agent per VM. A child runs on its parent's VM and never gets its own. | Operator: the cheap option. The parent owns the VM, so it owns what runs there. | agentd/vm |
| A3 | Depth is at most three: an agent starts subagents and subsessions, a subagent starts subsessions only, a subsession starts nothing. `permit` enforces it; a child keeps its parent's tools array, byte for byte. | Operator (2026-10-29). A subagent that leads work needs its own parallel workers, but a tree deeper than that is a fleet. A child with a different array would miss the parent's warm cache on a fork (R8), so the rule is in `permit`, as for a compaction fork. | core/tools, core/children |
| A4 | A subagent is a second agentd instance on the parent's VM, with its own DB, log and `state.md`. | Recovery, compaction, replication and the kill harness then cover it with no new code. "agentd runs exactly one agent" stays true. | agentd/vm, agentd/startup |
| A5 | A subsession runs its own loop with its own log. It is recorded like an agent and never resumed. The parent's log holds `subsession_started` (with the subsession id) and, later, one inbox item: the result or `subsession lost: <id>`. At startup, agentd turns each `subsession_started` with no result into a `subsession lost` item. | Operator. The parent's log stays serial: parallelism is N subsession processes, and agentd never runs steps concurrently. A lost subsession is one inbox item that the parent acts on (re-spawn or drop). | core/log, core/inbox, agentd/startup |
| A6 | Every subsession log is replicated to fleetd and kept like an agent's log; nothing is deleted by default. The dashboard shows children under their parent: running, completed and lost, each with its steps. | Operator: full traceability. A lost subsession's log shows what it did up to its last committed step, so the parent can read it before it re-spawns. | agentd/replication, fleetd/dashboard |
| A7 | Spawning does not block. The result arrives as an inbox item and follows a results contract with a size cap (Q6). | Operator. A blocking spawn gives no parallelism; an uncapped result spends the context the child was made to save. | core/tools, core/inbox |
| A8 | A subsession starts from a fork of the parent's context or from a fresh one; the parent chooses. Either way its context says that its role differs from the parent's. A subagent always starts fresh: before spawn, the parent writes its definition and `state.md`. A child does not see the parent's `state.md`. | Operator. A forked durable agent would carry the parent's identity and state. Writing the child's state first makes the parent state its intent. | core/context, core/state |
| A9 | A child's definition is a subset of its parent's: tools, grants, model, limits. Its budget is taken from the parent's, not added to it. agentd and fleetd check this, not the parent. | Operator. A definition that the agent can change is no guard (README, "Security"). | agentd/definition, fleetd/definitions, fleetd/model-proxy |
| A10 | Every model-proxy and gateway call carries `agent`. fleetd keys spend and grants by agent and rolls children up to their parent. The field is attribution, not authentication: the edge vouches only for the VM. | Operator: prepare Daffy for children now, while `fleet.db` is small. Anything on the VM can name any child, and A11 accepts that. | fleetd/model-proxy, fleetd/gateway, agentd/vm |
| A11 | Children share the parent's VM, tool user and files. This is trust, not a sandbox. | Operator. A per-child sandbox costs more than it gives on a VM the parent owns. | agentd/vm |
| A12 | The parent can give each child its own git worktree. Default: yes. | Operator. Parallel children that edit one checkout collide. | agentd/git |
| A13 | Kill and pause of the parent apply to its children. A child's escalation waits in the parent's inbox like any other item. | Operator. | fleetd/supervision, agentd/loop |
| A14 | The operator reaches a child only through its parent and the dashboard. A child has no Slack bot. A subagent's `send` goes to `parent` over the parent agentd's local socket, not through fleetd. Amended by V3 (2026-12-04): the operator reads a child directly, on the child's own dashboard pages from its own replica; every write (pause, kill, message, definition, grant) still goes through the parent. | Operator: no bot per child to make and remember. Parent and child share a VM, so the link needs no fleetd hop. V3: a child seen only through its parent's pages could not be observed; reads add no control path. | core/children, agentd/channels, fleetd/dashboard |
| A15 | A child uses the same compaction and limits machinery as its parent. Its settings default to the parent's. | Operator: the techniques do not change. | core/compaction |
| A16 | R1 comes first in the ROADMAP order. | Operator: it is the hardest item to add later. | ROADMAP |
| A17 | M7 may start before M6 is done: M6's done-when 4 and 5 wait only on the clock. An exception to the rule "do not start a milestone before the previous one is done". | Operator (2026-10-29). | milestones |
| A18 | The spawn tool descriptions and the identity block of each agent that can spawn say when to use a subsession and when a subagent: "must it remember anything after it reports?" | Operator: the parent must know the difference to use either well. | core/children, core/context |
| A19 | A subsession has gateway reads only. A tool that writes is refused in its `codemode`; the parent makes every outward effect. A subagent keeps its writes. | Operator. A subsession spawned again after a loss has new step ids, so a write could run twice. A subagent is durable, so its idempotency keys are stable. | core/children, fleetd/gateway |
| A20 | A deploy that reboots the VM waits for running subsessions, up to `deploy.subsession_wait` (default `10m`). At the timeout they are lost (A5). A restart of agentd alone does not end them: each is its own unit. | Operator. | agentd/vm "Deploy", daffy-a287 |
| A21 | Caps per VM, set in the agent's definition: `children.max_subsessions = 4` (every depth) and `children.max_subagents = 3`. A subagent's definition cannot raise them. | Operator: small VMs to start; the fields make them easy to raise. Per VM, so a subagent's subsessions cannot pass the cap. | core/children |
| A22 | A result and a subagent's `send` to `parent` are capped at `children.result_max = 8000` tokens. Over it, agentd cuts the text and names the cut and where the full text is. A cut never fails the item. The role block and the subagent's identity state the cap. | Operator: the work is done, so do not fail it; children must know the cap to write for it. | core/children, core/context |
| A23 | A fresh subsession or a subagent can use another model: one in the parent's `children.models` (default: the parent's model). A forked subsession uses the parent's model. | Operator: yes, within the subset. A list in the definition, not a ranking in the binary: the operator sets it per agent. | core/children, agentd/definition |
| A24 | A subagent ends only by its parent (`end_child`) or the operator. No TTL. Its data directory stays until fleetd has every event, then agentd removes it; fleetd keeps the replica. Its name is `<agent>/<name>`, `<name>` in `[a-z0-9-]+`. | Operator. | core/children, fleetd/definitions |
| A25 | Each child model runs on its own upstream: `children.upstreams` maps a model of `children.models` to an OpenRouter provider slug; a model it leaves out runs on `provider.upstream`. A subsession's definition and a subagent's get the parent's pin for their model, and `subset` refuses any other. The agent's own model stays on `provider.upstream`. Refines A23 and R9. | Operator (2026-11-04): the PM stays on a strong model and hands issue work to cheap children. A cheap model is on other hosts than the PM's (DeepSeek V4.1 Flash on DeepInfra, not Bedrock), and R9's one pin per agent refused it. Spike 2026-11-04 (daffy-8946): 29 steps on daffy-agent-1 for about $0.02. | core/children, agentd/definition |

## R4: merge rights for `daffy-pm` (2026-11-04)

Closes Q2 (`open.md`), option 1. Changes D4 in part.

| # | Decision | Reason | Lands in |
|---|---|---|---|
| M1 | `daffy-pm` can merge pull requests, and is the only agent that can. Only `daffy-pm` holds the `github.merge_pull_request` grant (gateway only, one App). The `main` ruleset still refuses direct pushes and requires a pull request; it allows merges. | Operator (2026-11-04): an agent that cannot merge cannot develop the project on its own. Option 1 needs no second App and works with today's integration. `daffy tools revoke daffy-pm github.merge_pull_request` removes it at once. | agents/pm, agentd/git |
| M2 | `daffy-pm` merges only when every required check on the PR's head is green and the PR has no conflicts, and passes `expectedHeadSha` so a push after the check is not merged. | A merge reaches `main` only through CI, as D4 meant. | agents/pm |
| M3 | `daffy-pm` does not merge, without an operator approval on the PR, a PR that changes `agents/`, `spec/decisions.md`, `spec/open.md`, `spec/milestones.md` or `.github/`. | The agent's own definition, the build contract and CI are the operator's to change (D6). | agents/pm |

## R6: fleet GitHub identity (2026-12-01)

Closes Q1 (`open.md`). The App was made 2026-11-30; `fleetd github-app check` passed on daffy-fleet on 2026-12-01 (fleetd 3d2fa2ea998d; answers in `fleetd/github-app.md`, Q-A and Q-D). I2's relay path is built by daffy-4aa945 and daffy-1884e6, the gateway's by daffy-7e9313.

| # | Decision | Reason | Lands in |
|---|---|---|---|
| I1 | The fleet's GitHub identity is the App `daffy-fleet[bot]` (6003610). fleetd holds its private key at `/etc/daffy/github-app.pem` (root, `0600`, `LoadCredential`) and mints 1 h installation tokens. The key is never in `fleet.db`, a log, an alert, the repo or an agent VM. Refines R1 and gateway invariant 6 for this one credential. Closes Q1. | exe.dev's `github` integration cannot use a custom App, and no exe.dev integration signs App JWTs. Like P11, a secret on the fleet VM is the price of one fleet identity. | fleetd/github-app, fleetd/gateway |
| I2 | Agents' git goes relay → `fleetd` peer integration → `/v1/git` → GitHub, with repo grants in `git_grants`. The gateway's `github` backend uses fleetd's token directly. Supersedes D1 and D11; D2's relay stays. | One credential path, no credential at exe.dev or on a VM, revokes at once, and fleetd records each push. | fleetd/github-app, agentd/git, agentd/vm |
| I3 | Commits: author `<agent>`, email `6003610+daffy-fleet[bot]@users.noreply.github.com` (`daffy.git.email`), trailer `Daffy-Agent: <agent>` by convention; each PR body names the agent. | GitHub links the commit to the bot; the name and trailer name the agent. | agentd/git, agents/pm |
| I4 | D4 holds for the App: the `main` ruleset refuses it, and the App is never on its bypass list. `git-main-refused` and `github-api-main-refused` check it. | The token writes through git and the API. | agentd/git |

## Harness profiles and JS plug-ins (2026-12-04)

Proposed by daffy-96c58b (plan pl-99c890, step 9). Approved by the
operator on 2026-12-04 (daffy-6f54c7). Detail in `core/harness.md`.

| # | Decision | Reason | Lands in |
|---|---|---|---|
| H1 | The harness is agentd's loop, its settings in the definition and JS plug-ins at fixed plug points: gate hooks and the context function. No swappable harness: no other agent CLI or loop runs in the VM in its place. | Operator (2026-12-04): a swappable harness is the most flexible and the least observable. One loop keeps one log, one recovery and one set of dashboard pages. | core/harness |
| H2 | Two profiles, picked by the runner, never by a definition field. Durable: `agentd` and `agentd subsession`. Procedure: one `agent()` call of a procedure run. What each has and lacks is the table in `core/harness.md`, "Profiles". A tool the procedure profile lacks is removed from the call's `tools.enabled`, not refused. | They differ in recovery: durable resumes mid-turn, procedure runs a lost call again whole. Removing, not refusing, lets one definition serve both. | core/harness, daffy-b7aca2 |
| H3 | A plug-in is source text inline in the definition: no file path, no module, no `import`. | The definition version then versions the code, and fleetd keeps every version with no new store. | core/harness |
| H4 | A plug-in is a pure function of one JSON input. It runs in the codemode QuickJS child as the tool user, with no `execute`, a clock fixed at `input.now` and `Math.random` seeded from the input. One contract in both profiles. | Pure code has nothing to replay and no effect to run twice. One runtime, already sandboxed, and a plug-in moves between profiles unchanged. | core/harness |
| H5 | Durable replay rule: a plug-in's output reaches the agent only through an event that commits it (`hook_verdict`, `step_completed`, the receive transaction, `Prefix.system`, a seed). Recovery reads that event and never runs the plug-in again; a run whose output did not commit had no effect. | Byte-equal requests after a kill and a warm prompt cache need stored text, not a second run (R13, context rule 2). A logged output also needs no runtime check on a new binary. | core/harness, core/hooks, core/context |
| H6 | Procedure profile: plug-in outputs are logged for the dashboard and never read back. A lost call runs again whole, its plug-ins with it. | A call is never resumed, so it needs no replay rule. | core/harness, daffy-b7aca2 |
| H7 | JS hooks only at the gate points (`pre_step`, `post_step`, `on_receive`, `on_idle`), with the protocol, verdicts, `match`, `timeout` and `on_error` of `cmd` hooks, in one chain with them. A hook has exactly one of `cmd` and `js`. A procedure call runs JS hooks only. | A pure function at a notify point changes nothing. One protocol keeps one gate code path. A procedure VM has no hook files the script can name. | core/hooks |
| H8 | The context function renders only the `system` blocks of a prefix (1 to 3), and runs only where a prefix is rendered: each compaction, `Init`, `Emergency`, a fresh subsession's seed and a procedure call's start. It never sets the tools array, the model, `thinking`, the tail or the envelope. | The prefix is fixed between compactions, so the cache stays warm. The tools array changes only at a compaction (R8); the tail and envelope are stored text. | core/context, core/compaction |
| H9 | A context function that fails gives the default blocks and raises `context_plugin_failed`; the compaction completes. | Failing the compaction would throw away the fork's work and pause the agent after `compaction.max_failures`. The alert is loud, and the next compaction tries again. | core/context, core/log |
| H10 | A parent can give its subagent JS plug-ins in the definition it writes. | A pure plug-in changes only the child's verdicts and prefix, and the parent already writes the child's definition (A9). `cmd` hooks keep the path checks. | core/hooks, core/children |

## M9 planning: primitive pages (2026-12-04)

Source: the operator's note of 2026-12-04 and plan pl-99c890, phase A
(seed daffy-bec7d0). Approved by the operator on 2026-12-04, with M9 in
`milestones.md` (daffy-6def23).

| # | Decision | Reason | Lands in |
|---|---|---|---|
| V1 | `/agents/<a>` is an Overview of five primitives: context, model, trigger (the prompt that starts a turn), tools, harness. Each has one detail page. The Log moves to `/agents/<a>/log` and stays the source the pages read; Children stays. Menu: Overview, Context, Model, Trigger, Tools, Harness, Log, Children. | Operator: live observability of all five on any agent. One page holding all five is too much (rejected); the M4 tabs kept beside five new pages give about 13 items and the same data twice (rejected). | fleetd/dashboard, M9 |
| V2 | The M4 tabs fold in: `state.md` and Files under Context, Inbox and timers under Trigger, Tools under Tools, the raw definition editor under Harness. Every definition field is shown on exactly one primitive's page; the field-to-primitive map is in `fleetd/dashboard.md`, and a test fails on a field with none. | One place per datum. The map is the contract the reads and the pages share, and the test keeps it whole as fields are added. | fleetd/dashboard, agentd/definition |
| V3 | Every subagent and subsession has the same pages, read only, from its own replica, with its own menu. A subsession's definition is its parent's at the spawn step, narrowed by the spawn input. No child page has a form; each names the parent as the place to act. Amends A14: reads of a child are direct, writes still go through the parent. | Operator: a child had only a log page, and its `state.md` and Definition links led to the parent's. Child actions (pause, edit, message) would reverse A14 and need new control paths (rejected); read-only pages meet the need. | fleetd/dashboard, core/children |
| V4 | The M4 agent URLs answer 301 to their new page with the query kept; their streams answer 204. Action (`POST`) paths do not move. | Bookmarks and links in alerts and Slack messages keep working; forms and scripts that post need no change. | fleetd/dashboard |
| V5 | The reads behind the primitive pages are pure functions in `daffy-core` (`fleet::dashboard`), one set for an agent and a child, over the replica and `fleet.db` they are given. | Front ends only translate (PHILOSOPHY). The same reads serve children now and a procedure's agents later (M10). | fleetd/dashboard, ARCHITECTURE |

## Procedures (2026-12-04)

Proposed by daffy-b7aca2 (plan pl-99c890, step 12). Approved by the
operator on 2026-12-04, with M10 (daffy-b78719), except K14, which waits
on Q9 (`open.md`). Detail in `core/procedure.md` and
`fleetd/procedures.md`.

| # | Decision | Reason | Lands in |
|---|---|---|---|
| K1 | A procedure is one JS file: a literal `export const meta = {…}` header, then a script with one default export. fleetd reads the header with a parser of its own and never runs JS to read it. Stored in `fleet.db` and versioned as definitions are. | Operator (2026-12-04). One file keeps header and code consistent; a literal keeps the header readable with no runtime in fleetd. CRUD from the CLI, dashboard and agents needs a store, not a repo. | core/procedure, fleetd/procedures |
| K2 | The script API is `agent(opts)`, `step(name, fn)` and `execute(tool, args)`. Time and randomness come only from the run: `Date.now()` is the time of the last answered call, `Math.random()` is seeded from the run's seed. Answers reach the script in call order. No other IO. | A script that is a function of its input, seed and journal replays to the same calls; a script that is not fails loudly as `journal_diverged`, never silently (pl-99c890 risk 4). | core/procedure |
| K3 | Every call is journaled in fleetd, its only writer, before it has an effect. A pure `procedure::decide` in the core says, per call, run, answer from the journal, run again, resend or diverged. | One writer and one pure decision: the runner on the VM holds no state, so a lost VM loses nothing that fleetd lacks. | core/procedure, fleetd/procedures |
| K4 | One ephemeral exe.dev VM per pass of a run, created and removed by fleetd, with a sweep and a fleet-wide cap. The VM's disk is never part of the contract: each agent call gets its own workdir, removed at its end. | Isolation per run with no standing machine (alternative 5). A workdir per call defines the disk error out of existence: no call can come to need another's files, so a resume on a new disk acts as the first pass (risk 5). Orphans cost money, so the sweep is not optional (risk 9). | fleetd/procedures, core/procedure |
| K5 | `on_lost` = `resume` (default), `restart` or `fail`, within `limits.max_passes`. Resume replays the journal on a new VM; restart starts a new epoch with an empty journal. A pass lost before its first call always tries again. | Operator (2026-12-04). A run lost at minute 40 should not start over (alternative 9); a script whose author knows it is not replay-safe picks restart or fail. | fleetd/procedures |
| K6 | A finished run can be forked at call N: a new run with calls 1..N-1 copied from the journal, the same input and seed, and the parent's version or another one. | Amend a finished run without paying for its first calls again; the journal is needed for the run page anyway. | fleetd/procedures, core/procedure |
| K7 | An `agent()` call has gateway reads only; the script's `execute` makes every write, with a key that is stable across passes. | As A19: a lost call runs again whole with new keys, so a write in it could run twice. The script's key is `run-<id>/<epoch>/0/<n>`, which the gateway answers from its record on a resend. | core/procedure, fleetd/gateway |
| K8 | A procedure has its own grants, `proc:<name>` in `tool_grants`, and operator caps (daily cost, models) in `procedure_caps`. Meta limits only narrow. No procedure text and no agent tool changes grants or caps. | A text that an agent can save is no guard (README, "Security"). Agents may edit procedures (acceptance 5); the operator still bounds what any run may do. | fleetd/procedures |
| K9 | Triggers: manual, schedule (cron with a time zone), agent (a fleet tool plus `trigger.agents`), url (a per-procedure token), fleet events and Slack messages. No GitHub webhook. A run's depth stops trigger loops. | Operator (2026-12-04): one generic hook and one curl in ci.yml need no setup in GitHub's UI (alternative 7). | fleetd/procedures |
| K10 | Procedure VMs are managed through a second exe.dev token, in the integration `daffy-exe-proc`, with `cmds = ["new", "rm", "ls"]` and bound to `tag:daffy-proc` where exe.dev allows it. fleetd creates and removes only VMs with that tag and a name of its own form. Amends P9: `daffy-exe-api` keeps its token and `cmds`. | Operator (2026-12-04). Widening `daffy-exe-api` to `new` and `rm` would let one token remove any agent's VM; a second token keeps that power apart and revocable alone (pl-99c890 risk 1). Whether exe.dev can bind a token to a tag is checked live first; if not, fleetd's name and tag rule is the only bound. | fleetd/procedures, agentd/vm |
| K11 | A budget refusal (`run_budget`, `proc_budget`, `fleet_budget`) ends the run `failed` `budget`: no wait, no auto resume. `daffy proc resume` runs it on from the journal. The kill switch cancels every run. | A run has no inbox to wait in; a waiting VM costs money. The journal makes a later resume cheap. | fleetd/procedures, fleetd/model-proxy |
| K12 | The `fleet` backend gets procedure tools; `proc_run`, `proc_cancel`, `proc_save`, `proc_revert` and `proc_delete` are its first tools that write. | Acceptance 5: agents add, edit and run procedures. Each needs a grant. They amend `fleetd/fleet-tools.md` invariants 1 and 2 and need the R3 security review before they ship. | fleetd/fleet-tools, fleetd/procedures |
| K13 | A pass replays the journal even when its `runtime` differs from an earlier pass's; a change that alters the script's path fails `journal_diverged`. Unlike a codemode step (`core/codemode.md`). | A deploy would otherwise end every run in flight; a procedure's divergence check is per call, so a runtime change cannot give a silent wrong answer. | core/procedure |
| K14 | The trigger URL is `POST /proc/<name>` on fleetd's public port 8001, with a bearer token per procedure, a rate limit, and one 401 for every bad token or unknown name. PROPOSED pending Q9. | Port 8001 is already public for Slack (P11), so a CI runner or a home server reaches it with one curl and no exe.dev login (pl-99c890 risk 2). | fleetd/procedures, fleetd/slack |

## Dashboard design system (2026-12-04)

Source: the layout audit of the live fleet on 2026-12-04 and plan
pl-a3042e (seed daffy-35b33f). L2 to L5 are the operator's answers of
2026-12-04. Detail in `fleetd/dashboard-design.md`.

| # | Decision | Reason | Lands in |
|---|---|---|---|
| L1 | The artboards give the look (fonts, colors, borders); `fleetd/dashboard-design.md` gives the layout and how content of any length behaves. Where they disagree, the design file wins and the artboard is updated. | The artboards hold short values: on the live fleet every broken page matched its artboard. | fleetd/dashboard-design, fleetd/dashboard |
| L2 | A side pane is 400 to 560 px wide, stands beside the main pane only when the main pane keeps 640 px, and holds short reference blocks only. Content that can grow without bound is in the main pane. | Operator. The pane was 320 px at every width with 32 px columns, and ran thousands of px past an empty main pane. One column for every page (rejected): more scrolling for short reference data. Reference cards above the tables (rejected): pushes the page's main content down. | fleetd/dashboard-design |
| L3 | JSON is shown as a structured view rendered by the server: multi-line strings as lines, JSON in a string unpacked, large values closed with their size, the exact raw text behind a `raw JSON` disclosure. | Operator. Wrapped pretty JSON alone (rejected) leaves a 10 KB string one paragraph of `\n` escapes. A client-side viewer (rejected) breaks "each page renders with no script". | fleetd/dashboard-design |
| L4 | The look stays: 12 px Tahoma and Courier New, grid tables, bevels. Spacing moves to one scale (2, 4, 8, 12, 20 px); cell padding goes from 2 px 6 px to 4 px 8 px. | Operator: the styling is fine, the spacing and wrapping are not. | fleetd/dashboard-design |
| L5 | The layout audit (`cargo xtask dash-audit`) is not a gate yet: it runs as `dash-shots` does and at each sign-off. The gate is the static `check:dash-ui`. Revisit when the audit has run clean for a milestone. | Operator. A gate needs a headless Chromium pinned in CI and in the Linux gate image. | fleetd/dashboard-design, xtask |
| L6 | One `ui` module in `features/dashboard` writes all table, list, code and JSON markup and every class name; a page gives data and each value's kind. Raw markup elsewhere is a budget that only falls. | Each page wrote its own HTML strings and wrapping rules, and `daffy.css` patched pages by id. A kind per value puts the wrapping decision in one place (PHILOSOPHY: deep modules, ratchets). | fleetd/dashboard-design, ARCHITECTURE |
| L7 | Every value has one content kind (identifier, number, time, label, status, prose, code, structured), and the kind alone sets its wrapping. `overflow-wrap: anywhere` is for code only. | On a table cell it makes the least width one character; with one `nowrap` column beside it, auto layout gave the others 32 to 52 px. | fleetd/dashboard-design |

## Dashboard charts, text and frame (2026-12-04)

Source: a prototype of 110 static pages built on the live fleet's data
on 2026-12-04, which the operator reviewed page by page (plan pl-a3042e,
seed daffy-098383). L10 is PROPOSED until the operator's review of the
spec. Detail in `fleetd/dashboard-design.md` and `fleetd/dashboard.md`,
"Charts".

| # | Decision | Reason | Lands in |
|---|---|---|---|
| L8 | The dashboard has charts. A chart is a component of the design system: server-rendered HTML and SVG, no script, no library; the hover is `title`; a detail table goes with it where the page has none. Amends P2 ("a small charting library"). | Operator. The tables answer "what is it now"; nothing answered "when did it change" (a cost spike, a compaction rhythm, an alert beside a pause). A library (rejected): script on every page, against "each page renders with no script". | fleetd/dashboard-design, fleetd/dashboard |
| L9 | A mark's place and size are SVG attributes and its color is a class. No dashboard code writes a `style` attribute. | The page's `Content-Security-Policy` is `default-src 'self'`, which blocks a `style` attribute. `style-src 'unsafe-inline'` (rejected): it loosens the policy for a drawing concern. The prototype used `style` and ran from files, where no policy applies. | fleetd/dashboard-design, fleetd/auth |
| L10 | Charts use the theme colors first (`--blu` the measure, `--gray` neutral, `--red` and `--amb` status only). For the identity of unordered parts there are eight categorical hues, `--k1` to `--k8`, a set per theme, fixed to the entity. Agents never take a hue. Amends L4 ("the look stays") by these tokens only. PROPOSED. | Token kinds, inbox sources and actors have no order, so one hue in steps would lie. Eight is the most that stay apart under color-vision deficiency. Small multiples in one hue (rejected): three plots where one stacked plot shows the whole. | fleetd/dashboard-design |
| L11 | Every word on a page carries value, and a value is shown once in a component: no sentence that repeats a title, a legend or the marks; no legend for one series; a note of at most four words; no text that explains why a block exists. A block with nothing to compare is not drawn. | Operator, on the first prototype: each chart had a subtitle, a tag and a paragraph of rationale, and the reader could not find the marks. | fleetd/dashboard-design |
| L12 | The Overview has one small chart in each primitive's cell. The detail charts are on the primitive's own page, in one row above its tables. The blocks of a row end level. | Operator. One page with every chart (rejected, the first prototype): dense blocks beside blank ones, and no path from summary to detail. | fleetd/dashboard, fleetd/dashboard-design |
| L13 | The page frame is three layers that do not look alike: a filled site bar with the menu, a title line that starts with the breadcrumb, and boxed tabs. One mark of "you are here" in a layer; a count of zero has no badge. Amends the header, menu, breadcrumb line and `Agent: <a>` heading of M4 and M9. | Operator. Five stacked rows of links before the content. Two rows of one look, each with a bold underlined item (rejected, the second prototype): they read as two menus. | fleetd/dashboard-design, fleetd/dashboard |
| L14 | A page's charts share one range: `?days=<n>`, 14 by default, or `all`. Days are UTC days. | One control a page, said once (L11). A range per chart (rejected): a form in every figure. | fleetd/dashboard |

## Driver models (2026-12-09)

Supersedes D8.

| # | Decision | Reason | Lands in |
|---|---|---|---|
| D12 | Drivers run on Sonnet: `model = "anthropic/claude-sonnet-5.5"` for every driver and for a new agent's definition, except `daffy-pm`, which runs on Neon: `model = "google/gemini-4-neon"`, `provider.upstream = "google-vertex/global"`. Its Anthropic child models stay on Bedrock through `children.upstreams`. A child names its model; DeepSeek V4.1 Flash is the default and the first of `children.models`. | Operator (2026-12-09): daffy should run on cheaper models; drivers are in scope; model choice rests on external benchmarks, not in-house ones; default to Sonnet, with Neon for daffy-pm. Over the 30 days to 2026-12-09 nearly all model spend was Opus. No in-house benchmark. | agents/pm; the steward and researcher definitions (outside this repo) |
