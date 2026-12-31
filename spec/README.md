# Daffy spec

Daffy runs fleets of durable agents. One agent per VM, one `fleetd` for the
fleet. This directory is the build contract. `human/` is the source of
intent. This directory is the source of detail.

## Layout

The spec mirrors the crates. For example, `spec/core/step.md` specifies the
code in `crates/core/src/step.rs`.

```
spec/
  README.md        this file: rules, glossary
  cli.md           CLI contract for every binary
  milestones.md    M0-M7, each with a runnable "done when"
  ROADMAP.md       status of M0-M7 and the plan after M6
  RESEARCH.md      temporary research: exe.dev and pi (2026-10-25)
  decisions.md     decided items + one-line rationale
  open.md          open questions
  core/            daffy-core: shared by agentd and fleetd; procedure.md: the
                   procedure file, script API and journal
  agentd/          the agent daemon; browser.md: the browser as a granted
                   tool (daffy-e31115, PROPOSED)
  fleetd/          the fleet daemon; websearch.md: the web search backend (R2, PROPOSED);
                   github-app.md: the fleet GitHub App (R6, PROPOSED);
                   self-hosted.md: self-hosted listeners, Ed25519 machine auth,
                   proxy operator auth, VmDriver/AWS contract (daffy-61eadb);
                   chat.md: daffy's own web chat and the inbound queue
                   (pl-112b69);
                   procedures.md: procedures, runs, triggers (K1-K14);
                   dashboard-design.md: the dashboard's layouts, components
                   and content kinds (L1-L7);
                   ux-snapshot.md: scrubbed fleet.db snapshot and a read-only
                   local fleetd for UX review
  agents/          agents that run on Daffy: definition, identity, tests (M6)
  tui/             daffy-tui: the dashboard in a terminal
  human/           the operator's intent: human-spec.md, design notes
  notes/           the operator's first notes and prompt (2026-10-23); later notes, not plans
  spike/           throwaway experiments: nixos/, a NixOS VM flake
```

Crates: `crates/core` (daffy-core), `crates/agentd` (the `agentd`
binary), `crates/daffy` (the `daffy` CLI), `crates/fleetd` (M3),
`crates/kill-harness` (the kill harness, a test tool), `crates/tui` (the
`daffy-tui` binary).
`agentd/channels/cli.md` specifies both the socket in `crates/agentd` and
the client in `crates/daffy`.

Reading order: this file, `core/log.md`, `core/step.md`, then any file.

## How to read a spec file

Every file has the same sections:

1. **Purpose**: two lines.
2. **Data**: exact schemas (SQL, Rust types).
3. **Functions**: high-level. What exists and what each one does.
4. **Invariants**: statements that are always true. Each one is testable.
5. **Failures**: each failure and the behavior it causes.
6. **Tests**: given/when/then. Each one becomes a real test.
7. **Config**: definition fields and defaults.
8. **Not in scope**.

The contract is the data, the invariants and the tests. Functions describe
intent, not implementation. If a function description conflicts with an
invariant, the invariant wins. Fix the spec in the same change.

Configuration: every limit, threshold and default that can be configurable is
a field in the definition. Each spec file lists its fields and defaults in a
"Config" section before "Not in scope". A spec file must not hardcode a value
that an agent could need to change.

Errors: an error that the model sees names the fix. If the valid values are
known, the error lists them. A missing setting fails with an error, not a
silent default. Example: `no operator address. Send to one of: cli,
chat:dm/pm`.

The same rule applies to every error that a person or an agent reads:
stderr, exit messages, CLI output, alerts. Each one says what failed, the
values involved (path, field, seq, step_id), and what to do next. A
failure is loud: it never only goes to a log that nobody reads.

Security: a definition, a hook or a guard that the agent can change is no
guard. Hooks are policy, not containment. From M3, tools run as a user
that cannot write `<data>`, the definition or the hooks (O14). In M0-M2 the
agent runs as the operator on the laptop. That risk is accepted.

Markers:

- **OPEN**: not decided. Links to `open.md`. Do not implement past it.
- **PROPOSED**: suggested, not yet confirmed by the operator. Treat as OPEN.

## Glossary

Use these words exactly. Do not introduce synonyms in code or docs.

| Term | Meaning |
|---|---|
| agent | A named, persistent entity. Defined by a definition. Runs on one VM. An agent with no parent owns its VM. |
| parent | The agent or subagent that started a child. A child has one parent. Only an agent starts subagents; a subsession starts nothing. |
| child | A subagent or a subsession. Runs on its parent's VM. |
| subagent | A durable child: its own agentd instance, DB, log and `state.md` on its parent's VM. |
| subsession | A child for one task: its own loop and log, recorded like an agent, never resumed. Its result, or `subsession lost`, reaches the parent as one inbox item. |
| child path | A child's name from the VM's agent: `<agent>/<name>` (a subagent), `<agent>/sub-<step_id>` or `<agent>/<name>/sub-<step_id>` (a subsession). Sent as `x-daffy-agent`; names its definition and replica in fleetd (`core/children.md`, "Attribution"). |
| result item | The one `subsession:<step_id>` inbox item that ends a subsession for its parent, with status `done`, `failed`, `ended` or `lost` (`core/children.md`, "Subsession"). |
| lost | A subsession with a `subsession_started`, no result item and no running unit. Its result item names its last committed step. It is never resumed: the parent spawns it again. |
| role block | The text at the end of a subsession's seed that names its task and its parent, and says it is not the parent (`core/children.md`, "Seed"). |
| worktree | A child's own git worktree of its parent's `tools.workdir`, on its own branch `agent/<parent>/...` (`agentd/git.md`, "Children's worktrees", A12). |
| cascade | A pause, hold or kill of a parent reaching its descendants (`core/children.md`, "Cascade", A13). |
| agentd | The daemon on an agent's VM. Runs exactly one agent. The only writer to that agent's DB. |
| fleetd | The daemon on the fleet VM. Model proxy, gateway, agent messaging, definitions, supervision, dashboard. |
| operator | The human who runs the fleet. |
| definition | The TOML document that describes one agent: identity, model, scopes, limits. Schema: `agentd/definition.md`. From M3, fleetd stores its versions. |
| definition version | `sha256:<first 12 hex of the file's sha256>`. From M3 also fleetd's number: `v<n> (sha256:<12 hex>)`. |
| log | The append-only `events` table in an agent's SQLite DB. The source of truth for execution. |
| event | One row in the log. |
| seq | An event's position in the log. The only ordering. |
| step | One model call or one tool call. The unit of durability. |
| step_id | The `seq` of a step's first `step_started` event. |
| attempt | One execution of a step. A rerun is a new attempt of the same step. |
| in-flight step | A step with a `step_started` event and no `step_completed` event. |
| effect policy | What recovery does with an in-flight step: `rerun`, `verify` or `surface`. |
| step boundary | The point after each `step_completed` commits, and after each wake. The loop decides the next action there (`agentd/loop.md`). |
| turn | The steps from a wake until the agent goes idle. In the log: a turn starts at a model step whose last earlier non-fork step is a model step with no `tool_use`, unless an `on_idle` `continue` verdict lies between them. The first model step of an agent also starts a turn. |
| turn_steps | The number of non-fork steps in the current turn. |
| idle | No step runs. agentd waits for an item, a due timer or a resume. |
| open tool call | A `tool_use` block in a completed model step with no tool step that has its `tool_use_id` (`core/step.md`). |
| paused | No step runs. Items still arrive and wait. Set by `agent_paused`, cleared by `agent_resumed`. |
| kill (an agent) | fleetd stops agentd on the agent's VM and holds the agent. The log and the data stay. "Start agent" undoes both (`fleetd/dashboard.md`, "Kill and start"). |
| kill switch | The fleet-wide stop: fleetd refuses every model call and pauses every agent (`fleetd/supervision.md`). |
| poisoned step | An in-flight step that crashed agentd too many times. Never run again. |
| idempotency key | A key that identifies one step (`<agent>/<epoch>/<step_id>`) or one gateway call in a step (`<agent>/<epoch>/<step_id>/<n>`). |
| epoch | A number per agent that a restore increments (R12). In the `agent` table. |
| hook | An external executable or a JS plug-in that agentd calls at a hook point. The log records its verdict. |
| harness | agentd's loop, its settings in the definition and its plug-ins. One per loop, with a profile. No swappable harness (`core/harness.md`, H1). |
| profile | `durable` (an agent, a subagent, a subsession) or `procedure` (one `agent()` call of a procedure run). Picked by the runner (H2). |
| plug-in | the JS source of a pure function in the definition, run in the codemode sandbox at a plug point: a gate hook or the context function (`core/harness.md`). |
| procedure | one JS file with a literal `meta` header and a script that mixes code with agent calls, stored and versioned in fleetd (`core/procedure.md`, K1). |
| run | one execution of a procedure version, from its trigger to `succeeded`, `failed` or `cancelled` (`fleetd/procedures.md`). |
| pass | one VM's part of a run: the script from its top, the journal answering what earlier passes did. A resume is a new pass. |
| journal | a run's calls in order, kept in fleetd: each `agent()`, `step()` and `execute()` with its args and its result (K3). |
| run call | one entry of a journal, numbered `n`. An agent call's executions each have a log of their own, `run-<id>/c<n>-<k>` (`run-<id>/e<epoch>-c<n>-<k>` from epoch 2). |
| trigger | what starts a run: manual, schedule, agent, url or fleet (K9). |
| trigger URL | PROPOSED pending Q9: `POST /proc/<name>` on fleetd's public port, with a token of the procedure (K14). |
| inbox | The single queue of items for an agent. Every input arrives here. |
| inbox item | One input: a message, a timer firing, a background tool result, a system notice. |
| channel | An adapter that connects an agent to one medium for messages: `cli`, `web`, `dashboard`. |
| address | Where `send` delivers a message: `<family>` or `<family>:<detail>`, or `operator`. |
| source | Where an inbox item or event came from, for example `chat:dm/pm`, `dashboard`, `agent:pm`, `timer`. Also the reply address. |
| sender | Who wrote an inbox item, set by the channel adapter from the medium. Several senders can share one source. |
| wake_policy | Decides `wake`, `defer` or `drop` for an inbox item. MVP: per row for `system` items (`core/inbox.md`), `wake` for all others. |
| alert | A message to the operator about a fault: an `alert_raised` event, a `system` item and a line on agentd's stderr. From M3, fleetd also sends it to the operator (`core/log.md`, "Alerts"). |
| envelope | The block that delivers inbox items to the model, with `now` and pending timers. |
| state | `state.md`. Agent-owned, medium-term understanding. Edited, never summarized. |
| archive | The DB table of items that compaction moves out of state. Dated, add-only, found with `search`. |
| handoff | Short-term note written at compaction: what the agent was in the middle of. |
| head | The point in the log where the current context starts: `new_head` of the last `compaction_completed`. |
| prefix | The tools, identity, state snapshot and handoff of a request. Stored in `compaction_completed`. |
| tail | Events after the head, rendered verbatim into context. |
| compaction | Fork, update state, move items to the archive, write handoff, move the head, store a new prefix. |
| fork | A model call that shares the current context prefix. Used for compaction, and as the seed of a `fork` subsession (`core/children.md`). |
| tools array | Every tool of the binary, in the `tools` part of a request. Fixed between compactions. |
| offer / permit / reach | What the model sees (the tools array) / what the model can call (`tools.enabled`) / what a call can touch (the VM). |
| codemode | The model writes a script that calls `execute` for each external tool call. It finds tools with `search_tools` (`core/codemode.md`). |
| gateway | The proxy in fleetd for external tools. The agent's log journals each call (R3), and the gateway records each call by its key (G1) (`fleetd/gateway.md`). |
| GitHub App | PROPOSED: the fleet's one GitHub identity, `daffy-fleet[bot]`. fleetd holds its key and mints installation tokens for git and the gateway (`fleetd/github-app.md`). |
| backend | An MCP server that the gateway reaches through an exe.dev integration. Its tools are named `<backend>.<name>`. |
| built-in backend | `fleet`: a backend that fleetd answers itself, with read-only tools over live fleet state (`fleetd/fleet-tools.md`, PROPOSED). |
| catalog | Every tool of every backend, in `fleet.db`. |
| grant | A row that lets one agent call a tool or every tool of a backend. Revoked grants keep their time, actor and reason. |
| scoped key | An agent's credential for the gateway and model proxy: the source VM name that the exe.dev edge sets (`agentd/vm.md`). Its grants define what it can use. |
| replica | fleetd's derived copy of an agent's log. |
| replicated_seq | The highest `seq` fleetd has acknowledged for an agent. |
