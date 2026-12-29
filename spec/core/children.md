# core/children

## Purpose

An agent starts children on its own VM: subsessions for one task and
subagents that are durable. Children run in parallel, a spawn does not
block, and the parent's log stays serial (decisions A1-A16).

## Data

### Kinds

| | subsession | subagent |
|---|---|---|
| lives | until its task ends | until its parent or the operator ends it (A24) |
| process | transient unit `daffy-sub-<step_id>`, `agentd subsession` | unit `daffy-child@<name>.service`, `agentd` |
| log | its own `agent.db` in `<data>/sub/<step_id>/` | its own `agent.db` in `<data>/children/<name>/` |
| recovery | none: never resumed (A5) | the full recovery of `agentd/startup.md` (A4) |
| replicated | yes (A6) | yes (A6) |
| context | `fork` of the parent's, or `fresh` (A8) | `fresh` only (A8) |
| definition | the parent's, narrowed by the spawn input | its own TOML, written by the parent (A8, A9) |
| `state.md` | none | its own, written by the parent before the start |
| reaches the parent | one inbox item: the result, or lost | `send` to `parent` |
| reaches the operator | never | through the parent and the dashboard (A14) |

A child has one parent. Depth is at most three (A3): an agent starts
subagents and subsessions, a subagent starts subsessions only, and a
subsession starts nothing. `child` in this file means either kind; the
parent of a subsession can be an agent or a subagent.

### Choosing a kind (A18)

The description of each spawn tool says what it starts, and the identity
block of every agent that can spawn has the text below
(`core/context.md`). The text:

- **Subsession**: one bounded task that ends with a result. Examples:
  implement one issue, review a diff, answer a research question, give
  a second opinion. Cheap to start. A lost subsession is spawned again.
- **Subagent**: a responsibility that outlives one task and needs its
  own memory. Examples: lead a milestone, own an area for weeks, run a
  check on a timer. It has its own `state.md`, timers and inbox, and
  escalates to you. You write its definition and its first `state.md`.
- **The test**: must it remember anything after it reports? No: a
  subsession. Yes: a subagent.
- **Whether to delegate**, and how much, is the definition's choice, not
  the harness's: some work suits a child, some is quicker alone. The
  caps (A21, A22) are the hard limit either way.

Beyond the caps, the built-in text says nothing about how much to
delegate: how readily a model should delegate differs by model and
version, so the amount belongs in the definition's `identity`, where an
agent tunes it per model. The refusals a spawn gets, and what the parent
does with each result, are the numbers to tune it from.

### Tools

Built-in tools (`core/tools.md`). A spawn is a start step, like a
backgrounded tool (`core/step.md`, "Backgrounded tools"): the step
completes at once, and the result comes later as an inbox item (A7).

| tool | input | output | policy |
|---|---|---|---|
| `spawn_subsession` | `task`, `context` (`fork` \| `fresh`), `tools?`, `model?`, `reasoning?`, `worktree?` (default `true`) | `started subsession <step_id>` | Verify |
| `spawn_subagent` | `name`, `definition` (TOML), `state` (the first `state.md`), `prompt` (why it starts and its first task; required for a new name, optional on a running one), `worktree?` (default `true`) | `started subagent <name>` | Verify |
| `end_child` | `child` (a step_id or a name), `reason` | `ended <child>` | Rerun |
| `list_children` | none | one line per child: id or name, kind, status, start time, cost | Rerun |

- **Verify.** The unit name holds the step_id or the name. The unit
  exists, or the child's data directory exists → it happened. A rerun
  cannot start a second child.
- **`tools`.** A subset of the parent's `tools.enabled`. Absent: the
  parent's, without the tools that a child cannot use ("Permit").
- **`model`.** `fork` uses the parent's model: the cache and thinking
  blocks belong to one model (R4, R17). A `model` with `fork` is an
  error. `fresh` can name any model in the parent's `children.models`
  (A23). The child runs on the parent's upstream for that model: its
  `children.upstreams` entry, or `provider.upstream` (A25,
  `Definition::upstream_for`). A fork keeps the parent's upstream.
- **`reasoning`.** `fresh` uses the input's level, or the parent
  definition's; `fork` keeps the parent's, since its context and its cache
  are the parent's (R17), and a `reasoning` with `fork` is an error. A
  subagent's own definition sets its level (`agentd/definition.md`).
- **`worktree`.** `true`: agentd runs, as the tool user, `git worktree add
  <tools.workdir>/.daffy/worktrees/<id> -b agent/<parent>/<id>` and sets
  the child's `tools.workdir` to that path (A12). First it makes
  `<tools.workdir>/.daffy/.gitignore` (`*`) unless one is there, so the
  parent repo's `git status` never lists `.daffy/`, whatever the repo's
  own `.gitignore` says. A subagent's branch is
  `agent/<parent>/<name>/main`: git cannot have `agent/<parent>/<name>`
  beside its own subsessions' `agent/<parent>/<name>/sub-<step_id>`. A `tools.workdir` that is
  not in a git repository fails the spawn: `tools.workdir <path> is not a
  git repository. Pass worktree = false to share it.` `false`: the child
  shares the parent's `tools.workdir`.
- **`end_child`.** A subsession: agentd stops its unit, and its item has
  status `ended`. A subagent: agentd stops its unit and keeps its data
  directory until fleetd has every event of its log, then removes it,
  as for a subsession (A24). fleetd keeps the replica.

### Permit

A child has the parent's tools array, byte for byte. `permit` refuses
the tools that a child cannot use (A3), as it does in a compaction fork
(`core/tools.md`). A forked subsession thus sends the parent's prefix,
and the warm cache serves it (R8).

| tool | subsession | subagent | refusal |
|---|---|---|---|
| `spawn_subagent` | refused | refused | `tool spawn_subagent is not available in a <kind>: only an agent starts subagents.` |
| `spawn_subsession`, `end_child`, `list_children` | refused | allowed | `tool <name> is not available in a subsession: a subsession starts nothing.` |
| `set_timer`, `cancel_timer` | refused | allowed | `tool <name> is not available in a subsession: it ends with its task.` |
| `send` | refused | `parent` only | `a subsession reports through its result. End your turn with the result.` / `send to parent only` |
| `codemode` | reads only (A19) | allowed | `tool <tool> writes. A subsession has gateway reads only: put the write in your result, and your parent makes it.` |

### Subsession

- **Start.** The start step writes `subsession_started` in the parent's
  log, then starts the unit `daffy-sub-<step_id>` through the root
  helper `daffy-sub-start@<step_id>`, as `daffy-bg-start@` does
  (`agentd/vm.md`). The unit runs `agentd subsession --data
  <data>/sub/<step_id>` as `daffy`, and tools run as the tool user. It
  has `Restart=no`. It is its own unit, so it survives a restart of the
  parent's agentd (O8).
- **Seed.** The first event of the subsession's log is
  `subsession_seeded`. It holds the request prefix that the subsession
  starts from, as a blob:
  - `fork`: the parent's tools array, prefix and tail at the start step,
    the same bytes as `compaction::fork_request` gives, then a role
    block.
  - `fresh`: the parent's tools array, an identity from the parent's
    definition, and a role block.
  - The role block says: `You are subsession <step_id> of <parent>. Your
    only task: <task>. You are not <parent>. End your turn when the task
    is done: your last message is your result. Your parent reads at most
    <children.result_max> tokens of it: put details in files and name
    them.` (A22)
- **Run.** The subsession runs the loop of `agentd/loop.md` on its own
  log, with compaction (A15). Its inbox holds the task as its first item,
  and nothing comes after it.
- **End.** The subsession ends at its first `GoIdle`. Its result is the
  text of its last model step. The unit writes the result and exits. A
  turn that ends on the upstream model's own `refusal`, with no text and
  no tool call, fails instead, with a reason that names the step
  (`core/provider.md`, "Stop reasons").
- **Result item.** agentd polls its subsession units, as it polls
  background jobs. When one ends, agentd calls `receive` with a
  `subsession:<step_id>` item:
  - body: the result. Over `children.result_max` tokens, agentd cuts it
    and adds `[cut: <n> of <m> tokens shown. Full result: step <seq> of
    subsession <step_id>'s log.]` (A22). A cut never fails the item:
    the work is done.
  - `meta`: `{step_id, status, started_at, ended_at, steps, cost_micros,
    worktree?, model}`. `status` is `done`, `failed` (a pause by
    `Agentd` in the subsession, or a turn that ended on a model refusal,
    with its reason), `ended` (`end_child`) or `lost`.
  - dedupe key: `subsession:<step_id>`. One item per subsession.
- **Lost.** At startup and at each poll, a `subsession_started` with no
  item and no running unit gives a `lost` item. The body names the last
  committed step of the subsession's log, so the parent can read what
  it did before it spawns it again. `agentd subsession` makes its log as
  `agentd init` does (`agentd/startup.md`, "Command line"): a kill leaves
  no log or a whole one, never one without its task. `agentd subsession`
  on a data directory that has a log refuses to start: `subsession
  <step_id> is not resumable.` (exit 3).
- **Log after the end.** The subsession's data directory stays until
  fleetd has every event (`replicated_seq` = `agent_seq`). Once its unit
  is gone, agentd pushes the tail that fleetd lacks (a lost subsession's
  last commits), then removes the directory. fleetd keeps the replica (A6). A subsession that has no
  log (killed before its log was whole, or its unit never started) has
  no replica: agentd removes its directory at once. A log that is there
  but does not open is not "no log": the directory stays
  (`agentd/replication.md`, "A child's data directory").

### Subagent

- **Start.** `spawn_subagent` checks the definition (A9, "Subset") and
  its `prompt`: a new subagent needs one, the reason it starts and its
  first task (daffy-d988). It saves the definition in fleetd as version 1
  of `<parent>/<name>`, `saved_by = agent:<parent>`. fleetd checks the
  subset again. The tool user writes `state` to the child's `state.md`.
  agentd makes the child's log with the prompt as its first item: a
  `parent` item, as the parent's `send` gives it, dedupe key
  `spawn_subagent:<step_id>`, with its `wake_decided` (`Wake`), committed
  with the log. Then agentd writes `subagent_started` and starts
  `daffy-child@<name>.service`. The child's first start finds the item
  pending and takes its first turn at once: no `send` is needed to wake
  it. The item does not pass the child's `on_receive` hooks: they have
  not run yet.
- **Run.** The unit runs `agentd --data <data>/children/<name> --parent
  <parent>`. It is a full agentd: recovery, compaction, timers,
  definition sync, replication. The kill harness covers it as it covers
  the parent. Its units there are processes (`agentd::processes`): each
  records its own pid, and a stop (`end_child`) sends SIGTERM, then
  SIGKILL after 12 s, to the process that holds the unit, so it returns
  within 17 s (daffy-730f1b).
- **Its subsessions.** A subagent spawns subsessions as an agent does.
  Their data directories are in its own: `<data>/children/<name>/sub/
  <step_id>/`, and their units are `daffy-sub-<name>-<step_id>`. Their
  items go to the subagent's inbox, not to the agent's.
- **Parent link.** `send` to `parent` writes to the parent agentd's
  socket. Its text is capped at `children.result_max`, cut as a result
  is, and the subagent's identity block says so (A22). The parent gets a `subagent:<name>` item; the reply address is
  the same source. The parent's `send` to `subagent:<name>` reaches the
  child as a `parent` item. Local only: no fleetd hop.
- **Definition.** The parent can save a new version with
  `spawn_subagent` on a running name: the start step then saves the
  version, and the child loads it at its next step boundary. fleetd
  keeps every version (`fleetd/definitions.md`).
- **End.** `end_child` stops the units of its running subsessions
  (`daffy-sub-<name>-<step_id>`) first, leaving its reason in their data
  directories as for a subsession's own end, then its unit, and writes
  `subagent_ended`.

### Subset (A9)

A child's definition is a subset of its parent's:

| field | rule |
|---|---|
| `tools.enabled` | a subset of the parent's |
| grants | the root agent's grants, less a revoke of the child or an ancestor; a grant to the child gives nothing its root lacks. Checked by fleetd at call time (`fleetd/gateway.md`, check 7). A new child needs no grant of its own. |
| `model` | `fork`: the parent's. Otherwise: one of the parent's `children.models` (A23). |
| `provider.upstream` | the parent's upstream for the child's model (A25). A subagent's definition that leaves it out gets it, and the parent's `provider.base_url`. |
| `children.upstreams` | for each of the child's `children.models`, the parent's upstream for that model (A25). A subagent's definition that leaves it out gets the parent's entries. |
| `children.models` | set: a subset of the parent's. Left out, it is the child's `model`, which the `model` rule checks: one error, not two. |
| `limits.daily_cost` | set, and at most the parent's |
| other `limits.*` | at most the parent's |
| `limits.budget_resume` | `"auto"` only if the parent's is; `"operator"` under either |
| `channels.enabled` | `parent` only |
| `operator.address` | `parent` |

A limit or `children.max_*` cap that the child's text leaves out takes
its default, capped at the parent's value: `spawn_subagent` writes the
parent's value into the text when the default is over it, so only a
value the parent wrote can be refused. `limits.daily_cost` has no
default: the child must set it. `limits.budget_resume` is a mode, not an
amount (`fleetd/model-proxy.md`, "Budgets"): a child that resumes by
itself spends its parent's budget without the parent's wait, so it needs
the parent's `"auto"`; its default `"operator"` is already the strictest,
so nothing is written into the text.

agentd checks the subset before a start. fleetd checks it again before
it saves the child's definition. The parent cannot skip either check.
A failure names each field, the child's value and the parent's.

### Attribution (A10)

Every request to the model proxy, the gateway and the replica endpoint
carries `x-daffy-agent`: the path from the VM's agent to the caller.
`<agent>`, `<agent>/<name>`, `<agent>/sub-<step_id>` or
`<agent>/<name>/sub-<step_id>`.

- fleetd accepts it only if it names the VM's agent or a descendant of
  it.
  Other values: 403 `wrong_agent`.
- `model_calls.agent` and the gateway's call record hold this value.
  Budgets sum a child's calls under the child and under each ancestor.
- The header records who made a call; it does not prove it. The edge
  vouches for the VM only, and every child shares the VM (A11).

### Cascade (A13)

- A pause of the parent freezes every subsession unit and sends `pause`
  (by `Parent`) to every subagent. A resume of the parent thaws them and
  resumes each subagent whose last pause was by `Parent`. A subagent
  paused by `Parent` pauses its own subsessions the same way, so a
  pause of the agent reaches depth three.
- A hold or kill of the parent in fleetd refuses every call from its
  descendants (`fleetd/model-proxy.md`, check 3), and fleetd stops their
  units with the parent's.
- A child's escalation is a `send` to `parent`. It waits in the parent's
  inbox like any other item.
- The operator can pause, resume and compact a running subagent by its
  path (`daffy fleet pause <agent>/<name>`; `fleetd/supervision.md`,
  "Commands to agentd"). The subagent's agentd polls fleetd for its own
  commands. Its pause is by `Operator`, so a resume of the parent leaves
  it paused. A subsession takes no command (daffy-acac).

### Events

| kind | log | payload |
|---|---|---|
| `subsession_started` | parent | step_id, context, model, tools, worktree, unit |
| `subsession_seeded` | subsession | parent, step_id, task, prefix blob |
| `subagent_started` / `subagent_ended` | parent | name, definition version, reason |

The `agent` row of a child's log has `parent`.

## Functions

- `subset(parent: &Definition, child: &Definition) -> Result<(),
  Vec<FieldError>>`: the table in "Subset".
- `seed(kind, parent_head, task) -> Seed`: the prefix blob and the role
  block of a subsession.
- `permit_child(kind, name) -> Result<(), String>`: the table in
  "Permit".
- `lost(log, running: &[StepId]) -> Vec<StepId>`: each
  `subsession_started` with no item whose unit is not in `running`.
- `result_item(step_id, outcome) -> InboxItem`: the item in "Result
  item".

## Invariants

1. A child has one parent. A subsession starts nothing, and only an
   agent starts subagents: depth is at most three.
2. A child's tools array is its parent's, byte for byte.
3. Each `subsession_started` in a parent's log has at most one
   `subsession:<step_id>` item, and at most one unit ever ran for it.
4. No step of a subsession runs after its unit ends. A subsession's log
   ends where it stopped.
5. The parent's log holds no step of a child.
6. Every child's log reaches fleetd. agentd removes a subsession's data
   directory only after fleetd has every event (at once when it has no
   log).
7. A child's definition passes `subset` in agentd and in fleetd.
8. fleetd accepts a request only if `x-daffy-agent` names the VM's agent
   or a descendant of it.
9. While the parent is paused or held, no model call of its descendants
   succeeds.

## Failures

| Failure | Behavior |
|---|---|
| A subsession's unit dies (OOM, VM reboot) | A `lost` item in the parent's inbox with the last committed step. |
| The parent's agentd restarts while subsessions run | They run on. Their items arrive after the restart. |
| A spawn over a cap (A21) | `Error`: the cap, the field that sets it, and the running children on the VM. No unit starts. |
| A child definition outside the subset | `Error` with each field, the child's and the parent's value. |
| A result or a `send` to `parent` over `children.result_max` | Cut, with the marker in "Result item" (A22). |
| `send` to `parent` while the parent's agentd is down | The child's `send` step completes `Error`: `parent <name> is not running.` The child tries again. |
| fleetd down at a subagent spawn | `Error`: the definition was not saved. No unit starts. |
| A new subagent's spawn with no `prompt` (or a blank one) | `Error`: `prompt: a new subagent needs one: why it starts and what to do first. It comes to it as its first item, from parent, and wakes it. Nothing was started.` The definition's own errors come first. No unit starts. |
| A child's `agent.db` is there but does not open (permissions, corruption, IO) | Its directory stays; each clean writes the error and its code to agentd's stderr (`agentd/replication.md`, "A child's data directory"). |
| An ended subsession's `result.json`, `ended.json` or `agent.db` is there but cannot be read | No item yet, never a wrong `lost`: the poll writes `agentd: cannot tell how subsession <step_id> ended: <error>. Its item waits.` and a hint to agentd's stderr, once per new error. The item comes at the first poll that reads them. |

## Tests

- Given a parent that spawns 3 subsessions in one turn, then the 3 run
  at the same time, the parent gets 3 items, and its log holds no step
  of theirs.
- Given a forked subsession, then its first request has the bytes of the
  parent's last request before the role block.
- Given a subsession whose unit is killed, then the parent gets one
  `lost` item that names the last committed step, and no second item.
- Given a kill of the parent's agentd while a subsession runs, then the
  subsession completes, and its item arrives once after the restart.
- Given `agentd subsession` on a data directory with a log, then it
  exits 3 with `not resumable`.
- Given a kill of `agentd subsession` at any commit, then its data
  directory has no log, or a whole one that a second start refuses.
- Given a rerun of a spawn step, then no second unit starts.
- Given a spawn of a new subagent with a `prompt`, then the child's log
  holds it as its first item, a pending `parent` item, and the child
  takes its first turn with no `send` from the parent. Given one with no
  `prompt`, then the spawn fails with the text in "Failures", and no unit
  starts.
- Given an ended subsession whose `agent.db` is corrupt or cannot be
  opened, when agentd cleans, then its directory stays and the clean
  names the error.
- Given a subsession whose script calls a gateway tool that writes, then
  the call is refused with the A19 text, and the backend gets nothing.
- Given 4 subsessions running on the VM, 2 of them a subagent's, when
  the agent spawns a fifth, then the spawn fails with the cap.
- Given a result over `children.result_max`, then the item's body is cut
  with the marker, and the item's status is `done`.
- Given a subsession that calls `spawn_subsession` or `send`, or a
  subagent that calls `spawn_subagent`, then the outcome is `Revoked`
  with the "Permit" text.
- Given a subagent that spawns a subsession, then the item reaches the
  subagent's inbox, and a pause of the agent freezes that subsession.
- Given a subagent with a running subsession, when the agent ends the
  subagent, then that subsession's unit is stopped too, and neither a
  sibling subagent's subsession nor one of the agent's own is.
- Given a child definition with a tool or a budget beyond the parent's,
  then agentd refuses it with the fields, and so does fleetd when it is
  sent directly.
- Given a child definition with `limits.budget_resume = "auto"` and a
  parent's `"operator"`, then agentd refuses it with that field; under a
  parent's `"auto"` it passes, and a text that leaves it out passes
  under either.
- Given a request whose `x-daffy-agent` names an agent of another VM,
  then fleetd answers 403 `wrong_agent`.
- Given a child's calls, then the parent's budget sums them, and a
  parent over its budget stops its children's calls.
- Given a paused parent, then its subsession units are frozen and its
  subagents are paused by `Parent`. A resume undoes both.
- Given two subsessions with `worktree = true` that edit the same file,
  then each edits its own worktree, and neither edit fails.
- Given an operator's `pause` of a subagent's path, then the subagent's
  agentd appends `agent_paused{by: Operator}` and acks it with the
  subagent's path (daffy-acac).
- Given a subagent that sends to `parent`, then the parent gets a
  `subagent:<name>` item, and its reply reaches the child.
- Given a kill of a subagent's agentd at any point, then the M1
  invariants hold on its log.

## Config

| field | default | meaning |
|---|---|---|
| `children.max_subsessions` | `4` | subsessions that run at once on the VM, at every depth. Set in the agent's definition; a subagent's cannot raise it (A21). |
| `children.max_subagents` | `3` | subagents on the VM (A21) |
| `children.result_max` | `8000` | tokens of a result item's body, and of a subagent's `send` to `parent` (A22) |
| `children.models` | `[<model>]` | the models a fresh subsession or a subagent may use (A23) |
| `children.upstreams` | `{}` | `<model> = <upstream>`: the OpenRouter provider of a child model that `provider.upstream` does not serve, for example `{ "deepseek/deepseek-v4.1-flash-1017" = "deepinfra/fp8" }`. Each key is one of `children.models` (A25). |
| `children.worktree` | `true` | the default of `worktree` in a spawn (A12) |

## Not in scope

- Depth beyond three: a subagent of a subagent, a child of a subsession
  (A3).
- Messages to a running subsession. It gets its task and nothing more.
- A sandbox per child (A11).
- A Slack bot per child (A14).
- Resuming a subsession (A5).
- The dashboard pages: `fleetd/dashboard.md` gets a children view under
  each agent (A6).
