# fleetd/dashboard

## Purpose

A web page that fleetd serves on port 8000. The operator sees each agent's
state and live log, and controls the fleet, with no SSH. Every action
calls the same core function as the `daffy` command on the fleet VM.

## Data

### Pages

fleetd renders each page as HTML on the server (P2). Every page has the
same site bar (`fleetd/dashboard-design.md`, "Page frame"; L13): the
fleet name, the menu, then the host, time, `live`, theme link, user and
sign out. The menu is Fleet, Chat (n), Inbox (n), Alerts (n), Events,
Definitions, Procedures, Tools (Chat: "Chat (`/chat/*`)"; Procedures: M10,
"Procedures (M10)"). `n` is the count
of pending inbox items and open alerts, shown as a badge and left out
when it is zero; for Chat it is the operator's unread messages. The time
is fleetd's, in UTC, to the minute.

An agent's pages (`/agents/<a>/...`) start with the title line: the
breadcrumb (Fleet, then any page between), the agent's name, its status
and its role (the running definition's `role`). Under it are the agent's
tabs (M9, "Primitive pages"): Overview, Context, Model, Trigger (n),
Tools, Harness (vN), Log, Children (n). Where this file says
"breadcrumb" or "the agent's menu", it means those parts of the title
line and the tabs. `n` of Trigger is the agent's pending
inbox items, `n` of Children its running children (M7), `vN` its
running version; without a loaded definition, `(vN)` is left out. The
tab of the page shown is bold, not a link. The role, the counts and
`(vN)` update live ("Live updates"). Before M9 the menu was Log | Inbox
(n) | state.md | Definition (vN) | Files | Tools | Children (n); its paths
redirect ("Old URLs").

| path | page | holds |
|---|---|---|
| `/` | Fleet | summary, kill switch, fleet budget, the agents table, open alerts (folded) |
| `/agents/<a>` | Agent: overview | alert boxes, summary, controls, one cell per primitive, the last log lines; on a phone, the send box (M9) |
| `/agents/<a>/context` | Agent: context | the request as the model gets it now, compaction, `state.md`, the files in view, Context fields (M9) |
| `/agents/<a>/context/files?path=<p>` | Agent: files | directory index or file text, read only ("Files"; M9 moves it from `/files`) |
| `/agents/<a>/model` | Agent: model | model and provider, calls, tokens, cache, cost and budget, Model fields (M9) |
| `/agents/<a>/trigger` | Agent: trigger | what woke the agent, dashboard transcript, send box, inbox items, last envelope, timers, channels, Trigger fields (M9; was `/inbox`) |
| `/agents/<a>/harness` | Agent: harness | runtime, loop, hooks and verdicts, poisoned steps, Harness fields, the definition editor, diff, versions (M9; was `/definition`) |
| `/agents/<a>/log` | Agent: log | alert boxes, the log with its filters (M9; was `/agents/<a>`) |
| `/agents/<a>/events/<seq>` | one event | the event as JSON (wire encoding of `core/log.md`), its blobs |
| `/inbox` | Fleet inbox | pending items of every agent, oldest first, `dashboard.page_rows` a page (`?skip=<n>`), send box with an agent list |
| `/alerts` | Alerts | alert rows, acknowledge |
| `/events` | Fleet events | `fleet_events`, newest first |
| `/definitions` | Definitions | each agent's running and latest version |
| `/tools` | Tools | backends, add-backend form, catalog with search, the agents that have each tool (M5, "Tools") |
| `/agents/<a>/tools` | Agent: tools | the agent's grants, grant form, recent gateway calls (M5, "Tools"); steps in flight, background jobs, recent tool steps, Tools fields (M9) |
| `/agents/<a>/children` | Agent: children | each child at every depth (M7, "Children") |
| `/agents/<a>/children/<c>` | Child: overview | the agent's Overview for the child, read only, from the child's replica; `<c>` is `<name>`, `sub-<step_id>` or `<name>/sub-<step_id>` (M7; M9 "Child pages") |
| `/agents/<a>/children/<c>/<p>` | Child: `<p>` | `<p>` is `context`, `context/files`, `model`, `trigger`, `tools`, `harness` or `log`: the agent's page of that name for the child, read only (M9, "Child pages") |
| `/agents/<a>/children/<c>/events/<seq>` | one child event | as `/agents/<a>/events/<seq>`, from the child's replica (M7) |
| `/procedures` | Procedures | each procedure as `daffy proc ls`, its next fire and 24 h cost, the newest runs (M10) |
| `/procedures/<p>` | Procedure | summary, Run, Enable or Disable, Delete, the versioned editor, diff, versions, triggers and meta (M10) |
| `/procedures/<p>/runs` | Procedure: runs | the procedure's runs, newest first (M10) |
| `/runs/<id>` | Run | status, error, summary, Cancel, journal, result, input, passes and VMs (M10) |
| `/runs/<id>/calls/c<n>-<k>` | Run: call | try `k` of agent call `n`: its journal entry and its replicated log, read only (M10) |
| `/runs/<id>/calls/c<n>-<k>/events/<seq>` | one call event | as `/agents/<a>/events/<seq>`, from the call's replica (M10) |
| `/runs/<id>/calls/c<n>-<k>/context`, `/model`, `/tools` | Run: call's primitives | the agent's Context, Model and Tools pages for the call, from its replica, read only (M10) |

Auth for every path: `fleetd/auth.md`. An unknown agent gives 404 with the
list of agent names.

### Sources

The dashboard keeps no data of its own, except `alert_acks`. Each value
comes from one source:

| value | source |
|---|---|
| status, VM state, `replicated_seq`, `agent_seq`, lag | `status()` of `fleetd/supervision.md` |
| log, inbox items, timers, pause, step in flight, context tokens, compaction | the agent's replica, through the projections of `core/log.md` |
| running definition | the last `definition_loaded` in the replica |
| latest definition, versions | `definition_versions` |
| cost, tokens, cache hit rate (24 h) | `model_calls` (`fleetd/model-proxy.md`) |
| kill switch, budget, holds, stops | `fleet_state`, `holds`, `stops` |
| alerts | `fleet_events` rows `alert`, and `alert_acks` |
| files | the agent VM, through `daffy files` (see "Files") |
| children, their status and cost | `children()` of `fleetd/supervision.md` ("Child status"), each child's replica, `model_calls` by path (M7) |
| the request now: its parts, their bytes and tokens, cache breakpoints, the head | the replica, through `core/context.md` `build` at the head and `context::size()`, read only: no model call (M9) |
| files in view, `state.md` | the replica's views (`agentd/files.md`) and the VM through `daffy files` ("Files") |
| model calls, tokens, cost of one agent or child | `model_calls` rows whose `agent` is its path (`fleetd/model-proxy.md`) (M9) |
| hooks and their verdicts | the running definition's `hooks.*`, the replica's `hook_verdict` events (`core/hooks.md`) (M9) |
| channels' state | the running definition's `channels.enabled`, the agent's open `channel_down` alerts (M9) |
| steps in flight, background jobs, tool steps | the replica: `step_started` with no `step_completed`; background start steps whose job has no end item (`core/step.md`, "Backgrounded tools") (M9) |
| a subsession's definition | the parent's replica: its running definition at the spawn step, narrowed by the spawn's input (M9, "Child pages") |

Cache hit rate is `cache_read / (input_tokens + cache_read + cache_write)`,
summed over the agent's `model_calls` of the last 24 h. With no calls, the
page shows `-`.

### Fleet page

The agents table has one row per agent, sorted by the status order of
`fleetd/supervision.md` ("Agent status"), then by name. Agents that need
the operator are thus at the top. Columns:

| column | value |
|---|---|
| select | a checkbox for bulk actions; the head's checkbox selects every row (with `dash.js`; hidden without it) |
| Agent | name, links to `/agents/<a>` |
| Status | the status, in capitals; `idle`, the quiet one, in gray lower case |
| VM | VM state from `ls` |
| Def | running version. `v5 (v6 saved)` if the latest is newer. |
| Seq | `agent_seq` |
| Lag | `agent_seq - replicated_seq` |
| Last event | kind of the last event in the replica |
| Age | time since that event |
| Inbox | pending items |
| Steps / day | model steps a UTC day over the page's chart range, a spark ("Charts"), with the agent's children; hidden on a phone |
| Cost 24h | USD, and the share of `limits.daily_cost`. From M7 it includes the agent's children (`fleetd/model-proxy.md`, "Budgets"). |
| Cache | cache hit rate |
| Alerts | open alerts |

A row for a status from `vm_<state>` to `rejected` has a red background.
`held`, `paused` and `stopped` have a yellow one.

`waiting` is not colored: it needs no one. Its Status cell says
`WAITING on <upstream> since <time>` and the agent's Overview has a
Waiting field with the retry count and the next try (`3 tries, next try
within 1m`). The wait is the agent's last `model_calls` row failing on
the upstream it pinned (`fleetd/supervision.md`, "Agent status"); its
`since` is that upstream's open `provider_down` outage, the tries are
the agent's calls pinned to it since then, and the next try is within
the backoff's ceiling (`core/step.md`, "Calls to fleetd").

While a `provider_down` is open, the Fleet page's first tile is
Upstream down (`<upstream> since <time>`, the count of waiting agents,
the last error, and `+N more` when more than one upstream is down), in
amber, and the Model page of each waiting agent shows the outage in its
Running fields (`anthropic since 5m (2 tries); next try within 1m`). The
Alerts page lists the `provider_down` row with its agents; their
`upstream_down` rows show delivery `quiet`.

The summary above the table is a row of stat tiles
(`fleetd/dashboard-design.md`, "Components"), not a table: while an
upstream is down, Upstream down first (above), then Agents (the count, a
segmented bar by status; any status but `working`, `waiting` and `idle`
needs attention), Cost of the last 24 h (a meter against the fleet
budget, the budget under it, `of $100.00 budget`, so the meter reads
without its form; `set budget` opens the Fleet budget form), Model calls of the
last 24 h with their tokens, Cache hit of the last 24 h (a meter),
Replication lag (the worst agent's), and Kill switch (`ON` or `OFF`;
`turn on` or `turn off` opens its form). The two forms keep their
actions ("Actions"); they are closed until the operator opens them,
but the Kill switch tile is open while the switch is on.

Under the summary and the charts come the agents table and its bulk
form first, so the fleet's health is in view without a scroll, then
Open alerts. The Open alerts table folds the open alerts of one path (an
agent, a child or the fleet) with one code into one row, the newest fold
first: its Raised and Text are the newest alert of that path, its Code
has the count of a repeat (`budget ×13`), its Ack acknowledges them all
(`Ack 13`). A child's `budget` or `fleet_budget` alert of a code its
ancestor has open folds into the ancestor's row, which shows the
ancestor (daffy-aaf7d5). While a fleet outage alert (`exe_api_down`,
`fleet_silent`) is open, each agent's `agent_down`, `replication_lag`
and `channel_down` fold under it too: its Code adds `+16` and its Text
`16 folded: agent_down ×4, replication_lag ×8, channel_down ×4.`, and
its Ack acknowledges those as well, so one outage is one row
(daffy-3666cd). A line over it links `/alerts`, where every alert has
its own row; on a phone the line of codes counts each open alert.

### Primitive pages (M9)

An agent is shown as five primitives (V1). Each has one page; the
Overview (`/agents/<a>`) has one cell per primitive. The Log stays apart:
it is the source every page reads, not a primitive. Children stays as
in M7.

| primitive | the page answers | path |
|---|---|---|
| Context | what does the model get in its next request, and how full is it? | `/agents/<a>/context` |
| Model | which model answers, on which upstream, and what does it cost? | `/agents/<a>/model` |
| Trigger | what woke the agent, what waits, and what can wake it next? | `/agents/<a>/trigger` |
| Tools | what can the agent do, and what is it doing now? | `/agents/<a>/tools` |
| Harness | which runtime, rules, limits, hooks and definition run the loop? | `/agents/<a>/harness` |

Today's tabs fold in (V2): `state.md` and Files under Context, Inbox
and the timers under Trigger, Tools under Tools, the definition editor
under Harness.

#### Definition fields

Every field of `agentd/definition.md`, "Fields", belongs to exactly one
primitive, and its page has a "Definition fields" key-value list
(`fleetd/dashboard-design.md`, "Components") that shows each of that
primitive's fields. It is in the page's main column, behind a closed
`details.more` (`show the 14 fields`): a reference most readers skip,
one line until asked for, so it leaves no void beside a longer block. It
is open when a field's saved value differs (the amber line below).

- An item a field: its label the dotted name, its value, and as notes
  its owner (the owner spec of `agentd/definition.md`, as text: its
  path, without a milestone note such as `(M3)`) and `default` when the
  definition leaves the field out.
- Value is the running definition's value, as TOML (kind code); a field
  the definition leaves out shows its default. A field whose value in the
  latest saved version differs shows `v<M>: <value>` under it, amber:
  saved, not yet loaded.
- A pattern row (`channels.<family>.*`, `hooks.<point>`) shows one item
  per table the definition has (`channels.slack.allow_from`,
  `hooks.pre_step`); none: the pattern, its value `-` in gray.
- A long value (`identity`, `compaction.prompt`, a hook list) is
  clamped (`fleetd/dashboard-design.md`, "Clamp").
- No other page shows a field in its "Definition fields" table. A page
  may still quote a value where it explains a number (`61.2k of
  compact_at 100k`).

The map is `daffy_core::fleet::dashboard::primitive_of(field) ->
Option<Primitive>`. A core test reads the "Fields" table of
`agentd/definition.md` and fails on a field with no row here, or a row
here with no field. A new field is a row in this table in the same
change (`agentd/definition.md`, "Fields"). A row's primitive is the
part of the loop the field changes, not the file that owns it.

| field | primitive |
|---|---|
| `name` | Context |
| `role` | Context |
| `identity` | Context |
| `model` | Model |
| `thinking` | Model |
| `reasoning` | Model |
| `max_tokens` | Model |
| `cache_ttl` | Model |
| `timezone` | Context |
| `context.js` | Context |
| `context.timeout` | Context |
| `version` | Harness |
| `provider.base_url` | Model |
| `provider.upstream` | Model |
| `provider.session_id` | Model |
| `provider.connect_timeout` | Model |
| `provider.idle_timeout` | Model |
| `provider.total_timeout` | Model |
| `provider.bytes_per_token` | Model |
| `tools.enabled` | Tools |
| `tools.workdir` | Tools |
| `tools.bash.timeout` | Tools |
| `tools.bash.max_timeout` | Tools |
| `tools.background.max_runtime` | Tools |
| `tools.background.memory_max` | Tools |
| `tools.background.cpu_quota` | Tools |
| `tools.codemode.timeout` | Tools |
| `tools.codemode.memory_max` | Tools |
| `tools.codemode.max_calls` | Tools |
| `tools.codemode.parallel` | Tools |
| `channels.enabled` | Trigger |
| `channels.send_to` | Trigger |
| `channels.down_alert` | Trigger |
| `channels.ambient_wake` | Trigger |
| `channels.<family>.allow_from` | Trigger |
| `channels.<family>.*` | Trigger |
| `channels.cli.max_text` | Trigger |
| `channels.cli.follow_buffer` | Trigger |
| `channels.web.max_text` | Trigger |
| `channels.web.allow_from` | Trigger |
| `operator.address` | Trigger |
| `operator.slack` | Trigger |
| `hooks.<point>` | Harness |
| `hooks.timeout` | Harness |
| `hooks.idle_max_continues` | Harness |
| `hooks.path` | Harness |
| `plugins.memory_max` | Harness |
| `state.path` | Context |
| `files.require_view` | Context |
| `files.git` | Context |
| `files.max_hash_bytes` | Context |
| `loop.max_parallel` | Harness |
| `loop.stop_grace` | Harness |
| `compaction.max_tokens` | Context |
| `compaction.compact_at` | Context |
| `compaction.keep_tokens` | Context |
| `compaction.idle_min_tokens` | Context |
| `compaction.max_steps` | Context |
| `compaction.max_failures` | Context |
| `compaction.models` | Context |
| `compaction.prompt` | Context |
| `limits.tool_output_lines` | Tools |
| `limits.tool_output_bytes` | Tools |
| `limits.blob_threshold` | Harness |
| `limits.disk_alert` | Harness |
| `limits.envelope_items` | Trigger |
| `limits.envelope_bytes` | Trigger |
| `limits.handoff_bytes` | Context |
| `limits.state_bytes` | Context |
| `limits.search_results` | Context |
| `limits.poison` | Harness |
| `limits.fleetd_wait` | Harness |
| `limits.upstream_wait` | Model |
| `limits.model_retries` | Model |
| `limits.turn_steps` | Harness |
| `limits.daily_cost` | Model |
| `limits.budget_resume` | Model |
| `definition.sync_wait` | Harness |
| `definition.retry` | Harness |
| `definition.check_every` | Harness |
| `replication.heartbeat` | Harness |
| `replication.batch_bytes` | Harness |
| `replication.lag_alert` | Harness |
| `children.max_subsessions` | Harness |
| `children.max_subagents` | Harness |
| `children.result_max` | Harness |
| `children.models` | Model |
| `children.upstreams` | Model |
| `children.worktree` | Harness |

Fields proposed by `core/context.md` (daffy-96c58b) and not yet in "Fields"
map so: `context.js` and `context.timeout` to Context (they render the
prefix the Context page shows). The seed that adds them to "Fields" adds
these rows here.

#### Overview

`/agents/<a>`, top to bottom:

1. The alert boxes of the agent ("Alerts"), as the log page had them.
2. The summary (Status, VM, Seq, agentd, Definition, Cost 24 h, Cache hit
   24 h) beside the Control fieldset: the head of the M4 agent page,
   moved here whole, with its actions.
3. The range line ("Charts"), then five cells, in the order of the menu.
   Each cell is a small chart ("Charts") over a small table: its title
   links to its page, and the table holds these facts and no others:

   | cell | facts |
   |---|---|
   | Context | tokens now (`context::size()`) of `compaction.compact_at` and `compaction.max_tokens`, as `61.2k of compact_at 100k (61%), max 120k`; the head: the seq, age and reason of the last `compaction_completed`, and its before and after tokens; `state.md`: version, size, age of the last `state_changed`; files in view and how many are `stale`; the prefix inputs that change at the next compaction, or `none` |
   | Model | the model in the prefix, and the definition's if it differs (`next compaction: <model>`); the upstream; calls, cache hit and cost of the last 24 h, the cost against `limits.daily_cost` with the children's share; the last call: age, status, duration |
   | Trigger | the item that woke the current turn or the last one: source, sender, the body's first line, age; pending items (deferred); the next timer: time, `in`, reason; the enabled channels, each `up` or `down` |
   | Tools | steps in flight: count and each one's logline detail; running background jobs; built-in tools enabled and gateway grants, as counts; tool steps of the last 24 h by outcome |
   | Harness | running and latest definition version, loaded when; agentd version, build, restarts; the loop: status, pause and its `by`, steps of this turn of `limits.turn_steps`; hooks by point; the last `block` or `replace` verdict; poisoned steps; replication lag |

4. The last 10 log lines ("Log lines"), and the link `Log`.

Below 700 px: the summary, the Control fieldset, the five cells stacked
(each its title and its first two facts), then the send box `Message
<a>`, which posts as the Trigger page's.

#### Context page

`/agents/<a>/context`:

- **Request now.** The request that `build` gives at the replica's head
  (`core/context.md`, "Layout"), one row per part: tools, identity,
  state snapshot, handoff, tail, envelope. Columns: Part, Bytes, Tokens
  (`provider::estimate(bytes)`), Breakpoint (the cache breakpoint after
  it, `core/context.md` "Cache breakpoints"), Changes when. Each row
  opens (`<details>`) to its text; the tools part to its JSON. A text of
  one line within 60 characters (the empty handoff's note) shows as it
  is, with nothing to open. The
  envelope row is the items an envelope would deliver now (pending, not
  deferred), not an envelope: none is built until delivery. The total
  is `context::size()`, the number compaction checks. With a context
  function (`context.js`, `core/context.md`), the `system` rows are the
  blocks it rendered at the head's compaction (`Prefix.system`), and
  the rows say so.
- **Tail.** The tail's blocks newest first, one row each of a data
  table: seq (links to its event), role, block (`assistant`,
  `tool_result <tool>`, `envelope`), tokens, first line (wraps in its
  cell). `dashboard.page_rows` per page (or `dashboard.page_events`
  when fewer: "Paging"), `?before=<seq>` pages back;
  the pager under it links `newer` and `older`.
- **Compaction.** Tokens now; `compact_at`, `max_tokens` and
  `keep_tokens`; the head (seq of its `compaction_completed`, reason,
  age, before → after); failures since; a running compaction.
- **Next compaction.** Each prefix input (`core/context.md`, "Prefix
  source") whose value from the running definition differs from the
  head's: model, thinking, reasoning, tools array, identity text. One
  line each, with the version that changed it. None: `The prefix is up to date.`
- **`state.md`.** Path (`files::state_path`), version, size against
  `limits.state_bytes`, last change (seq, cause), and its text, read
  from the VM as the files page reads it: a preview, clamped as a prose
  value ("Clamp" in `dashboard-design.md`). Link: open in Files.
- **Files in view.** The files of `files::context`: path (code, so a
  long one wraps in the side pane and on a phone; links to the files
  page), view seq, `current` or `stale` ("Files"). The first 10;
  the rest folded under them (`details.more`, `<n> more files`), so the
  side pane's block stays under a screen. Link: browse from
  `tools.workdir`.
- **Definition fields** of Context.

The files page moves under it: `/agents/<a>/context/files?path=<p>`,
with the breadcrumb Fleet > `<a>` > Context > Files, and the menu's
Context in bold.

#### Model page

`/agents/<a>/model`:

- **Running.** The prefix's model and thinking (from the head), the
  definition's `model` and `thinking` (a difference is `next
  compaction`), `max_tokens`, `cache_ttl`, `provider.upstream`, and
  the upstreams the proxy answered with in the last 24 h. An agent that
  waits on a down upstream has an Outage field too: `<upstream> since
  <time> (<n> tries); next try within <time>` (O26).
- **Last 24 h.** One row for the agent and one per child that called
  (`model_calls` by path, the agent's subtree): calls, input tokens,
  cache read, cache write, output tokens, cache hit rate, cost. A total
  row: the budget's sum (`fleetd/model-proxy.md`, "Budgets").
- **Budget.** `limits.daily_cost`, the 24 h cost with children, its
  share, `limits.budget_resume`, and the state: `ok`, or the open
  `budget` hold and its reason. The fleet budget and its state.
- **Calls.** The agent's last 50 `model_calls` (its own path only):
  time, step (links to its event), model, upstream, status or refusal,
  input, cache read, cache write, output, cost, duration. A refused or
  failed row is red.
- **Definition fields** of Model.

#### Trigger page

`/agents/<a>/trigger` holds the M4 inbox page ("Inbox parts") and:

- **Woke on.** A status line under the tabs, above the charts, not a
  box (it needs no action): the items that the last `inbox_delivered`
  delivered (id, source, sender, first line, received), or the timer
  that fired, with the turn's state: `working on it` while the turn runs,
  else `done <age> ago`. An idle agent with nothing pending: `idle since
  <time>. Next: the timer at <time>, or any item that wakes it.`
- **Timers**, moved from the M4 agent page: Fires, In, Repeat, Reason,
  Set (links to the `timer_set` event).
- **Channels.** One row per family of `channels.enabled`: family, state
  (`up`, or `down since <time>` from the open `channel_down` alert),
  allowed senders (`channels.<family>.allow_from`), and the send
  addresses of that family (`channels.send_to`).
- **Definition fields** of Trigger.

The send box, the transcript, the summary, the last envelope and the
inbox items keep the rules of "Inbox parts".

#### Tools page

`/agents/<a>/tools` keeps the M5 page ("Tools") and adds, above it:

- **In flight.** Each step with `step_started` and no `step_completed`:
  step (links), tool, the logline detail, attempt, started.
- **Background jobs.** Each running job: step, the command, started,
  runtime against `tools.background.max_runtime`.
- **Enabled.** `tools.enabled`, one row per tool with the first line of
  its description; the gateway's grants are the M5 table below.
- **Recent tool steps.** The last 50 tool steps: time, step (links),
  tool, outcome (`Error`, `Blocked`, `Poisoned` red), duration.
- **Definition fields** of Tools.

#### Harness page

`/agents/<a>/harness`:

- **Runtime.** agentd version and build, started, restarts
  (`NRestarts`), VM; replication: `agent_seq`, `replicated_seq`, lag.
- **Loop.** Status, the pause and its `by` and reason, steps of this
  turn against `limits.turn_steps`, `loop.max_parallel`, poisoned steps
  (each with Clear, "Poisoned steps").
- **Hooks.** One row per hook of the running definition: point, name,
  `cmd`, `match`, `timeout`, `on_error`; its last verdict (verdict,
  reason, age, links to the `hook_verdict` event) and its verdicts of
  the last 24 h by kind. A `block` or `replace` in the last 24 h is
  amber. A JS hook (`js`, `core/hooks.md`) is a row like a `cmd` hook:
  its `cmd` cell is `js` and the source's first line, the whole of it
  behind `<details>`.
- **Definition fields** of Harness.
- **Other agents.** Each other agent's running version (links to its
  Harness page), its latest amber where it does not run it, and a link
  to every agent's definition. Above the editor, not beside it: the page
  is one column, so the editor has its width.
- **Definition.** The M4 definition page whole: the note, the editor,
  Validate, Save, the diff and the versions with Revert. Its forms post
  to the same paths as before (`/agents/<a>/definition`, "Actions"), and
  answer 303 to `/agents/<a>/harness`.

#### Child pages

Every subagent and subsession has the pages of an agent: Overview,
Context, Model, Trigger, Tools, Harness, Log (V3). Their path is the
agent's with `/agents/<a>` replaced by `/agents/<a>/children/<c>`.
`<c>`'s second segment, when it has one, starts with `sub-`, and no page
name does, so `<name>/sub-<id>` and `<name>/<page>` cannot collide; a
subagent's name already cannot be `stream` or `events`
(`agentd/definition.md`).

- **Head.** The breadcrumb Fleet > `<a>` > Children > `<c>` > page (a
  subagent's subsession: Fleet > `<a>` > Children > `<name>` >
  `sub-<id>` > page), the heading `Child: <a>/<c> — <kind>` (`subagent`,
  or `subsession, fork` or `subsession, fresh`), and the child's own
  menu: Overview | Context | Model | Trigger (n) | Tools | Harness (vN) |
  Log. A subagent adds Children (n), its running subsessions, which
  links to `/agents/<a>/children#<name>`. A subsession has no `(vN)`.
- **Sources.** The child's own replica, the `model_calls` and
  `gateway_calls` rows of its path, its definition (below), and the
  parent's VM for its files (A2). A child page never reads the parent's
  replica, except a subsession's definition at the spawn step; never
  the parent's `state.md` or definition editor.
- **Definition.** A subagent's is its own: the last `definition_loaded`
  of its replica, its versions under `<a>/<name>` in
  `definition_versions`. A subsession has none (`core/children.md`): its
  Harness page shows the parent's running definition at the spawn step
  (the last `definition_loaded` before the `step_started` of
  `spawn_subsession` in the parent's replica), narrowed by the spawn's
  input: `tools.enabled` (the spawn's `tools`, or the parent's less the
  tools `permit` refuses), `model` (a `fresh` spawn's), `provider.upstream`
  (`Definition::upstream_for` of that model), `tools.workdir` (the
  worktree). A table names each narrowed field: Field, `<a>` v`<N>`,
  this subsession. Under it, the effective definition as TOML, read
  only, and the Permit table of `core/children.md` for its kind. Every
  "Definition fields" table of a subsession reads this effective
  definition.
- **Read only.** A child page has no form (A14 as amended by V3). Where
  the agent's page has one, the child's has one line, `Read only: act
  through <a>.` with a link to the parent's page that has it: Control
  and Clear → the parent's Overview (a pause or kill of the parent
  covers its children, A13); the send box → the parent's Trigger page;
  the editor, Save and Revert → the parent's Harness page (the parent
  saves a subagent's version with `spawn_subagent`); the grant form →
  the parent's Tools page. These lines, the breadcrumb and two links to
  the parent's event pages (a subsession's result item on its Overview,
  its spawn step in its Harness note) are the only links from a child
  page to its parent's pages.
- **Overview.** The child's row of the Children table as its summary,
  and the five cells. A `lost` subsession's Overview starts with the box
  of its last committed step (M7, "Children"). A done, failed or ended
  subsession's names its result item: `subsession:<id>`, its status,
  and the seq of its `inbox_received` in the parent's log (a link to the
  parent's event page).
- **Trigger.** A subsession's is its task: the first item, in full. It
  has no timers, no channels and no send box. A subagent's is an
  agent's: its `parent` items, its timers, the `parent` link as its one
  channel.
- **Harness.** One column, as the agent's: Runtime first (a short block
  beside the long ones would leave a void), then the narrowed fields, the
  Permit table, the definition as TOML, the loop, the hooks, the
  plug-ins and the "Definition fields".
- **An ended child.** Its pages show its replica as it ended. Its files
  page reads the VM, where its data directory may be gone (A24); a
  missing path is `not_found`, as for an agent.

#### Old URLs

The paths of the M4 tabs answer `301 Moved Permanently` to their new
page, with the query kept. Actions (`POST`) keep their paths.

| old (GET) | new |
|---|---|
| `/agents/<a>?<q>`, when `<q>` has `kind`, `q` or `before` | `/agents/<a>/log?<q>` |
| `/agents/<a>/inbox` | `/agents/<a>/trigger` |
| `/agents/<a>/definition` | `/agents/<a>/harness` |
| `/agents/<a>/files` | `/agents/<a>/context/files` |
| `/agents/<a>/children/<c>?<q>`, when `<q>` has `before` | `/agents/<a>/children/<c>/log?<q>` |

The streams of the moved pages (`/agents/<a>/inbox/stream`,
`/definition/stream`, `/files/stream`) answer `204 No Content`: an
`EventSource` stops, and a reload follows the redirect. `/agents/<a>/stream`
is the Overview's stream. An unknown agent is a 404 on the new path, as
before.

### Agent log page

`/agents/<a>/log` (M9; `/agents/<a>` before). Its head is the alert
boxes and one line: status, seq, lag. The summary, the Control fieldset
and the timers moved to the Overview and the Trigger page.

- The log shows replica events newest first, one line per event, in a
  log block ("Log lines"). The line text is the text output of `daffy
  log` (`agentd/channels/cli.md`), from the same function.
- Each seq links to `/agents/<a>/events/<seq>`, under the agent's Log
  tab: `In the log` and the events before and after it (when the
  replica has them), the event's seq, time (with its `ts` in ms), kind,
  source and step, then its JSON, the payload open. A child's and an
  agent call's event pages are the same under their own Log tab.
- Filters: a filter bar with one checkbox a group of kinds (Lifecycle,
  Steps, Gateway, Trigger, Context, Children: `?group=`), the single
  kinds behind `single kinds` (`?kind=`, as before), and text, which
  searches the replica's FTS table. A new event kind names its group
  where it is defined; a kind with none is in `Other`. `?before=<seq>` pages back by `dashboard.page_events`.
- The page follows new events at the top until the operator clicks
  "Stop following" or pages back; the button waits while the stream is
  disconnected. A child's log that has ended does not follow.
- An alert box at the top shows each open alert of the agent, with its
  action ("Actions"), as on the Overview.

### Inbox parts

The parts of the Trigger page (M9; the M4 inbox page, `/agents/<a>/inbox`):

- The transcript ("The dashboard channel") and the send box, beside the
  inbox summary and the last envelope; under them the inbox items.
- While the running definition does not enable `dashboard`, the send
  box is folded (`details.more`) under the summary `Send a message to
  <a>: <a> does not enable the dashboard channel`, open when a refused
  post kept its text.
- Under the send box, when a message sent now arrives, from the status:
  `<a> is WORKING: the item is delivered at the next step boundary.`
  (`idle`: it wakes the agent now; `paused`, `held`: it waits in the
  inbox; `stopped`, `vm_<state>`, `failed`, `crash_loop`, `silent`: it
  waits in fleetd's queue until agentd polls). The refusal's text in its
  place while the box is disabled.
- Inbox summary, from the `inbox` projection: the items that wait (and
  how many of them are deferred), the items received in the last 24 h,
  those by source family, those the wake decision dropped, and the time
  and seq of the last `inbox_delivered`.
- Last envelope delivered: the `text` of the last `inbox_delivered`, as
  the context got it, its XML entities read back to their characters
  (`<1m ago`, not `&lt;1m ago`); a preview, clamped as a prose value
  ("Clamp" in `dashboard-design.md`), the whole behind `show all`.
- Inbox items, newest first, `dashboard.page_rows` per page,
  `?before=<id>` pages back: Id (links to its event), Received, Source,
  From, State (`pending`, `deferred`, `delivered`, `dropped`), Body. A
  pending row is yellow; a body keeps its line breaks and is clamped. On
  a phone: Id, State and Body. Under the table the pager: `n of N
  items.` and the links to newer and older items.

### Children (M7)

`/agents/<a>/children` shows each child of the agent under its parent,
as the dashboard shows the fleet (A6): one table, the agent's
subagents and subsessions, and under each subagent its own subsessions.
Running children come first, then the rest newest first. Columns:

| column | value |
|---|---|
| Child | `<name>` or `sub-<step_id>`, links to `/agents/<a>/children/<c>` |
| Kind | `subagent` or `subsession`, and `fork` or `fresh` for a subsession |
| Status | `fleetd/supervision.md`, "Child status", in capitals: running or working blue, done green, ended amber (it stopped before `done`), failed and lost red |
| Model | the child's model |
| Upstream | the upstream that served its most recent call that reported one, `-` when none did (`fleetd/model-proxy.md`, "Calls table"; daffy-3792a0) |
| Started | the `subsession_started` or `subagent_started` time |
| Ran | from the start to the end, or to now while it runs; the end in its `title` |
| Steps | the steps in the child's replica |
| Cost | USD of its whole life, its descendants' too, from `model_calls` |
| Worktree | the worktree path, if any, less the directory every worktree is under, which the count line above the table names |

A `lost` or `failed` row has a red background. Each child has the
pages of an agent, read only, from its own replica (M9, "Child pages").
Its log page (`/agents/<a>/children/<c>/log`) is the agent log page
("Agent log page") on the child's replica, with the child's head and
menu. A lost subsession's Overview names its last committed step at the
top: the last `step_completed` in its own replica (not one its fork
copied from the parent), with its `step_started`: what it did before it
was lost (A6). The children pages have no form: the operator acts on a
child through its parent (A14 as amended by V3). The log has no filter;
`?before=<seq>` pages it. Before M9 the child's page was its log, with
the agent's menu, whose `state.md` and Definition led to the parent's.

### Log lines

The agent log and the Fleet events page show one line per event in a log
block: a monospace block with the column titles on top, newest first.

```
TIME      SEQ    KIND                  DETAIL
17:41:58  48207  step_completed        ok 4.1s: 2311 in, 1204 out, cache read 58904, stop tool_use
17:41:54  48205  wake_decided          item 48204: wake, inbox not empty
15:44:20  48187  alert_raised          poisoned: step 48172 crashed agentd 3 times
```

- `TIME` is `HH:MM:SS` (UTC on the dashboard; `daffy log` uses the
  definition's `timezone`). The time's title is the full date and time.
- `SEQ` is 7 characters wide and `KIND` 22; a longer value gets one
  space after it. On the dashboard each line is a grid row of these
  columns (`ui::log`): the first columns keep their width and never
  break (the kind column holds the longest kind whole; a longer actor
  ends in an ellipsis, the whole in its title), and the detail wraps
  under itself in its own column, so the block never scrolls sideways.
  When the lines span more than one UTC day, the date (`div.day`)
  stands before the first line of each day. Below 700 px the first columns share
  one row and the detail goes under them, indented 2ch.
- `DETAIL` is a one-line summary of the payload per kind (a tool step's
  name and the path, command or address it works on; a model step's
  tokens and stop reason, then `, upstream <name>` when the response names
  the upstream that served it; an alert's code and
  text; an inbox item's source, sender and body), whitespace folded, at
  most 160 characters. A kind or payload version the binary cannot read
  shows its payload JSON. The payload itself stays on the event's page.
- Fleet events have a `BY` column (23 wide) before `DETAIL`, the row's
  actor; the row's agent leads the detail.
- Each line has a class by its kind (`logline::Tone`): `bad` (the red
  row tint) for `alert_raised`, `step_poisoned`, a `poisoned` step
  outcome and fleet `alert`; `warn` (the amber tint) for a step outcome
  of `error`, `blocked`, `revoked` or `interrupted`, a
  `gateway_call_completed` that is not `ok` and `compaction_failed`;
  `gray` for `wake_decided`, `timer_set` and `timer_cancelled`.
- A fleet event has no page of its own: when its detail is cut, the
  line has its payload behind `show all` under the detail.
- The format is `daffy_core::logline`, one function per log.

### Live updates

Each page has a stream: its path plus `/stream` (`/stream` for the fleet
page). The stream is SSE (`text/event-stream`).

```
id: <cursor>
event: patch
data: {"op": "replace" | "prepend" | "remove", "id": "<element id>", "html": "<fragment>"}
```

- Every page of "Primitive pages", every child page and every page of
  "Procedures (M10)" has a stream (M9, M10). A child page's stream wakes on its agent's tree; the Model page's
  also on `fleet.db` (a `model_calls` row); the Context page's files
  part as the files page's. The Overview patches each cell as a part.
- fleetd keeps one `tokio::sync::watch` per replica, set after each
  replica commit (`agentd/replication.md`), one per agent's tree, set
  after each commit of the agent's replica or a child's, and one for
  `fleet.db`, set after each write that changes a row. A stream wakes on
  the watches that its page reads (a children page: its agent's tree),
  renders the changed parts with the page's own templates, and sends one
  `patch` per part.
- `cursor` is the last replica seq or `fleet_events` seq that the stream
  sent. A reconnect with `Last-Event-ID` resumes from it.
- A comment line `: ping` every `dashboard.ping`, with `event: ping`
  (`EventSource` hides comments from the script). Without a message for
  2 × `ping`, the page shows `live: disconnected`. The browser
  `EventSource` reconnects. A stream ends when fleetd's stop starts
  (`fleetd/supervision.md`, "Stop").
- `/static/dash.js` applies patches. It is the only script. It has no
  dependencies and does nothing else, except the theme link and the
  "Stop following" toggle.
- Every page works with no script: a reload shows the new state, and
  forms post as plain HTML forms.

### Actions

Each action is a `POST` (`fleetd/auth.md`, "Writes"). A success answers
303 to the page it came from. A refusal answers 409 with the page and an
error box: what failed, the values, and what to do. Every error box (a
refusal, a failed read, a 404) is the artboards' alert box (`.box.alert`).
An agent not in `agents` answers the 404 page; a failed write of
`fleet.db` the 500 page, never a refusal. The definition editor's Save
and Revert answer so too.
A post with no `Content-Type` (a script's bare `POST`) is read as a form,
so an empty one gets the action's refusal, not 415. A number field that is
missing or not a number (Save's `base`, Revert's `version`) is 0, so it
gets the action's refusal, not 422.

| action | path | calls | refused when |
|---|---|---|---|
| Kill switch on | `/fleet/kill {reason}` | as `daffy fleet kill` | reason empty |
| Kill switch off | `/fleet/unkill` | as `daffy fleet unkill` | |
| Fleet budget | `/fleet/budget {usd \| off}` | as `daffy fleet budget` | not a number |
| Hold | `/agents/<a>/hold {reason}` | as `daffy fleet hold` | |
| Release | `/agents/<a>/release` | as `daffy fleet release` | not held |
| Pause | `/agents/<a>/pause {reason}` | queue `pause` by `operator` | |
| Resume | `/agents/<a>/resume` | queue `resume` by `operator` | kill switch on, held, stopped |
| Compact now | `/agents/<a>/compact {reason}` | queue `compact` by `operator` | paused |
| Kill agent | `/agents/<a>/stop {reason}` | "Kill and start" | reason empty |
| Start agent | `/agents/<a>/start` | "Kill and start" | not stopped |
| Clear poisoned step | `/agents/<a>/poisoned/<step_id>/clear` | "Poisoned steps" | no such poisoned step |
| Acknowledge alerts | `/alerts/ack {ids, note}` | insert `alert_acks` rows | |
| Bulk | `/fleet/bulk {op, agents}` | one of pause, resume, hold, release per agent | as each action |
| Send | `/agents/<a>/send {msg_id, text}` | "The dashboard channel" | see there |
| Validate | `/agents/<a>/definition/validate {text}` | the save checks, no row | |
| Save | `/agents/<a>/definition {text, comment, base}` | `definitions::save_on` | base not latest, checks fail |
| Revert | `/agents/<a>/definition/revert {version}` | `definitions::revert_by` | no such version |
| Add backend | `/tools/backends {name, url}` | as `daffy tools backend add` | name used, URL not an integration, first refresh fails |
| Remove backend | `/tools/backends/<b>/remove` | as `daffy tools backend rm` | no such backend |
| Refresh | `/tools/backends/<b>/refresh` | as `daffy tools refresh <b>` | no such backend |
| Grant | `/agents/<a>/tools/grant {pattern}` | as `daffy tools grant` | not in the catalog |
| Revoke | `/agents/<a>/tools/revoke {pattern, reason}` | as `daffy tools revoke` | reason empty, nothing to revoke |
| Run procedure | `/procedures/<p>/run {args?, back?}` | as `daffy proc run`, by `dashboard:<email>` | args not JSON, procedures off, disabled, kill switch, queue full |
| Validate procedure | `/procedures/<p>/validate {text, base}` | the save checks, no row | |
| Save procedure | `/procedures/<p>/save {text, comment, base}` | `procedures::save_on` | base not latest, checks fail, deleted |
| Revert procedure | `/procedures/<p>/revert {version}` | as `daffy proc revert` | no such version, checks fail |
| Enable, Disable | `/procedures/<p>/enable`, `/disable` | as `daffy proc enable`, `disable` | |
| Delete procedure | `/procedures/<p>/delete` | as `daffy proc rm`; 303 to `/procedures` | runs not ended |
| Cancel run | `/runs/<id>/cancel {reason}` | as `daffy proc cancel`, by `dashboard:<email>` | the run has ended |
| Resume run | `/runs/<id>/resume` | as `daffy proc resume`, by `dashboard:<email>` | not ended, succeeded, a code a fork must fix |
| Fork run | `/runs/<id>/fork {at, version?}` | as `daffy proc fork`, by `dashboard:<email>`; 303 to the new run | not ended, `at` out of range |

A refused Resume names the cause and its action: `the kill switch is on.
Turn it off on the Fleet page first.` A refused Save with a stale `base`
shows the diff from `base` to the latest, and keeps the text in the
editor.

Bulk runs each agent's action in its own transaction. The page lists each
agent and its result. Enter in its Reason field submits nothing; only a
button does. The same holds for the Reason field of an agent's Control
fieldset.

A read-only operator's page draws no action form (`fleetd/auth.md`,
"Writes"): no Control fieldset, kill switch, budget, bulk or Ack form or
checkbox (the tables lose their select column), no send box, no backend,
grant or revoke form, and no Save, Validate, Revert, Enable, Disable,
Delete, Run, Cancel, Resume or Fork. A definition's and a procedure's
source is shown in a textarea they cannot edit. Every link, tab, `GET`
form (a search, a filter) and copy control stays, as does the site bar's
sign out. The page's live patches carry none of these either: the stream
renders the page with the same builders, in the request's
`ui::limits::Limits`, whose `read_only` is the operator's.

### Commands to agentd

The dashboard uses the commands of `fleetd/supervision.md` ("Commands to
agentd") with a `by` column. agentd applies them as below.

| op | by | agentd does | as |
|---|---|---|---|
| `pause` | `fleetd` | `agent_paused{by: Fleetd}` unless paused | supervision.md |
| `resume` | `fleetd` | `agent_resumed{by: Fleetd}` if the last pause is by `Fleetd` | supervision.md |
| `pause` | `operator` | `agent_paused{by: Operator, reason}` unless paused | `daffy pause` |
| `resume` | `operator` | `agent_resumed{by: Operator}` if paused | `daffy resume` |
| `compact` | `operator` | a compaction request | `daffy compact` |

The `reason` of an operator command starts with the actor, for example
`dashboard:me@example.com: waiting on review`. The agent log thus shows
who paused it.

### Kill and start

"Kill agent" is the kill of one agent. It does not end the agent or
remove its data: the log, the replica and the definition stay. A kill
has two parts, and each part is necessary:

- agentd stops, so no step runs, and a running tool step stops as on
  SIGTERM.
- fleetd holds the agent, so its model calls are refused, and a reboot of
  the VM that starts agentd again leaves the agent paused.

Kill agent does these steps:

1. Insert a `holds` row and a `stops` row with the reason, and append
   `agent_held` and `agent_stopped`. The hold queues a `pause` and refuses
   model calls, the agent's and its descendants' (M7).
2. Through `daffy-exe-api`: `ssh <a> /run/wrappers/bin/sudo -n /run/current-system/sw/bin/systemctl stop agentd`. agentd
   stops as on SIGTERM (`loop.stop_grace`). From M7 the same command
   names `'daffy-child@*'` and `'daffy-sub-*'` too, so the agent's
   children stop with it (A13).

"Start agent": `ssh <a> /run/wrappers/bin/sudo -n /run/current-system/sw/bin/systemctl start agentd`, then delete the
`stops` and `holds` rows, append `agent_started` and `agent_released`.
agentd starts its subagents again at startup (`agentd/vm.md`, "Units");
each subsession that the kill stopped is lost (A5).

```sql
CREATE TABLE stops (                 -- agents whose agentd the operator stopped
  agent  TEXT PRIMARY KEY,
  since  INTEGER NOT NULL,
  reason TEXT NOT NULL
);
```

While a `stops` row exists, the status is `stopped` and fleetd raises no
`agent_down`. A reboot of the VM starts agentd again. The hold keeps it
paused and refuses its model calls until "Start agent".

### Poisoned steps

A poisoned step is complete (`step_completed{Poisoned}`, `core/step.md`).
It never runs again. A poisoned model step also pauses the agent by
`Agentd`. "Clear poisoned step" for step `s`:

1. Check that the replica has `step_poisoned` for `s`.
2. If the last pause is by `Agentd` and its reason names step `s`, queue
   `resume` by `operator`.
3. Insert `alert_acks` for the `poisoned` alert of `s`.

The alert box shows the step's tool, its attempts and its last error, and
links to the step's `step_started` event.

### Alerts

```sql
CREATE TABLE alert_acks (
  alert_seq  INTEGER PRIMARY KEY,    -- fleet_events.seq of the `alert` row
  at         INTEGER NOT NULL,
  by         TEXT NOT NULL,          -- the actor (fleetd/auth.md)
  note       TEXT NOT NULL DEFAULT ''
);
```

An alert is open until it has an `alert_acks` row. An ack also appends
`fleet_events` `alert_acked {alert_seq, note}`. An ack changes nothing in
an agent. A new alert with the same code is a new row, so it is open
again.

Every page shows an alert's text as prose: its line breaks kept, clamped
("Clamp" of `dashboard-design.md`) with the whole behind `show all`; a
provider's JSON answer in it (`Body: [...]`) is a JSON view, closed past
`dashboard.json_collapse`. The
Fleet page's open alerts and the Alerts page's rows are tables (Raised,
Agent, Code, Text, Ack), alike: newest first, an open alert's row red
(`bad`) with its code bold red, Raised as the time of day for today and
the date and minute before (the whole time in `title`), and each
`http://` or `https://` URL in the text a link. An open alert's Ack
posts `/alerts/ack` with its id alone (on the Fleet page, the ids of its
fold). The agent's Overview and log page show each open alert in a compact box: code,
text, when raised, and "Clear poisoned step" for a poisoned step's.

The Alerts page also lists each procedure run's push to the operator
(`proc_push`, daffy-e0d2d1) of the last 24 h with its delivery: Agent
`proc:<name>` linking `/procedures/<name>`, Code the run's status,
Text its body, Ack `-` (a push has no ack and is never open).

An alert about a child's path (`pm/verifier`, daffy-8771) counts as its
agent's: the agent page shows its box, the agents table's Alerts cell
counts it, and its Agent cell shows the path and links to the child's
page (`/agents/pm/children/verifier`). A child's `budget` or
`fleet_budget` alert of a code its ancestor has open folds into the
ancestor's row on the Fleet page instead, which shows the ancestor
(daffy-aaf7d5).

### The dashboard channel

The `dashboard` family of `core/channels.md`.

Inbound:

1. The send box has a hidden `msg_id`: 16 random bytes, hex, made when
   fleetd renders the page.
2. `POST /agents/<a>/send` inserts an `inbound` row (`fleetd/chat.md`,
   "Inbound queue") with `kind = "dashboard"` and `event = {msg_id,
   text, user, email, sent_at}`.
3. agentd's inbound task gets the row and builds the item:

   | field | value |
   |---|---|
   | `source` | `dashboard` |
   | `sender` | `email`, or `user` if the email is empty |
   | `sent_at` | `sent_at` |
   | `dedupe_key` | `dashboard:<msg_id>` |
   | `body` | `text` |
   | `meta` | `{user}` |

4. `inbox::receive`, then ack, as for Slack. A second post of one form
   has the same `msg_id`, and the dedupe key drops it.

fleetd refuses a send, with no row, when:

- The agent's running definition does not have `dashboard` in
  `channels.enabled`. Error: `<a> does not enable the dashboard channel.
  Add "dashboard" to channels.enabled in its definition.` The send box is
  then disabled with the same text.
- `text` is empty, or longer than `daffy.fleet.dashboardMaxText`.

Outbound: `send` to `dashboard` has no effect outside the agent's log.
The adapter's `send` returns at once with `SentId` = the idempotency key.
The effect policy is `rerun`. The page reads the reply from the replica:
the `send` tool step and its `step_completed`.

agentd's inbound task (`fleetd/chat.md`, "Inbound queue";
`agentd/channels/web.md`, "Inbound") runs for
every agent with `--fleetd`, whatever the definition enables. It builds each
item from its row's `kind`. An item of a family that the definition does not
enable goes to `inbox::receive` as is, and the inbox drops it with
`wake_decided{Drop}`.

The transcript on the inbox page shows, in seq order, the newest
`dashboard.page_rows` of each `inbox_received` with source `dashboard`
and each `send` step to `dashboard`: Time, From, Message (its line
breaks kept, clamped), Seq, then the pager ("Paging"): older pages by
`?msg_before=<seq>`, since `?before=` pages the inbox items; each
pager's links keep the other's page and `?days=`. A reply
being sent says `sending`; one that failed is a red row with the error.
On a phone: the Message, its first line who wrote it and when.

### Chat (`/chat/*`)

The web UI for daffy's own chat, which replaces Slack (`fleetd/chat.md`;
`pl-112b69`). The data, the routing rules, the attachments, the redaction
and the invariants are that file's. This section is the dashboard's part: the
routes, the menu item and the frame.

| path | page |
|---|---|
| `/chat` | the DM list and the rooms list, each with its unread count; create a room, set its members |
| `/chat/dm/<a>` | the DM between the operator and agent `<a>`: its messages, its composer |
| `/chat/rooms/<room>` | a room's top-level feed, its members, its composer |
| `/chat/rooms/<room>/<thread>` | one thread of a room: its root, its replies, its composer |
| `/chat/blobs/<hash>` | one attachment, inline or as a download ("Attachments" there) |

- The menu's `Chat (n)` is the operator's unread messages
  (`chat_reads`), and a page of `/chat` marks that item, as every page marks
  its own.
- A page is a page like any other: the site bar and frame of
  `fleetd/dashboard-design.md`, the `ui` builders, a stream at `<path>/stream`
  ("Live updates", with `chat_messages.id` as the cursor), a no-JS baseline
  ("Invariants", 8), and no script but `dash.js`, which adds Cmd/Ctrl+Enter, a
  submit that does not reload, and a pasted image as an attachment.
- A message body is `TextRender::SafeMarkdown`: server-rendered, with zero
  raw HTML, an escaped value everywhere, and unclamped in a feed.
- A message shows its sender (the operator, an agent's name, or an external
  app), its time as every page's clock shows it, its attachments, and, for a
  redacted one, `redacted by <operator> at <time>`.
- `GET` renders; a post, a read cursor and a redaction are `POST`s with the
  `Origin` check of `fleetd/auth.md` ("Writes"). A read-only operator reads
  every page and posts nothing: no composer, no room form, no redaction
  (`fleetd/chat.md`, "Callers and routes").
- The transcript of the dashboard channel ("The dashboard channel") stays:
  it is an agent's inbox page, not a conversation. `/chat` does not replace
  it in Release 1.

### Files

fleetd reads an agent's files as user `agent`, through `daffy-exe-api`:

```
ssh <a> /run/wrappers/bin/sudo -n -u agent /run/current-system/sw/bin/daffy files ls  --path-b64 <b64> --limit <dashboard.dir_max> --json
ssh <a> /run/wrappers/bin/sudo -n -u agent /run/current-system/sw/bin/daffy files cat --path-b64 <b64> --max <dashboard.file_max> --json
```

- The exec shell of exe.dev does not have the NixOS `PATH`. Each command
  thus names its binary by absolute path. fleetd sends `Accept:
  application/x-ndjson` and reads the exit code from the last line
  (checked live 2026-10-27: `sudo -n -u agent ls` works this way, and a
  bare `sudo` exits 127).
- exec returns large outputs whole: 32 MiB arrived byte for byte through
  `daffy-exe-api` (checked live 2026-10-27). `dashboard.file_max` is thus
  the page's limit, not the API's.

- The path is base64 in the command. No shell quoting is thus necessary,
  and a path cannot add a command.
- `daffy files` is a subcommand of the `daffy` binary on the agent VM. It
  only reads. It opens no socket and needs no agentd.
- `ls` → `{path, entries: [{name, kind, size, mtime, mode, target}],
  truncated}`. `cat` → `{path, size, mtime, sha256, git: {commit, dirty} |
  null, binary, truncated, text}`. `text` is null for a binary file.
  `path` has symlinks resolved, `mtime` is unix ns (as a file view's),
  `sha256` is of the whole file. The answer is `daffy --json`'s envelope
  (`docs/cli.md`); on a failure fleetd reads its `code`. The page asks
  `ls` first, and `cat` when `ls` answers `invalid` (not a directory).
- The OS permissions of user `agent` decide what fleetd can read. The
  page sees what the agent's tools see.
- Every call is supervision's too: one that did not run is an outage of
  `daffy-exe-api`, and the first of an outage raises `exe_api_down` once
  (`fleetd/supervision.md`, "Failures"; the watch's `note_exe_api`). A
  command that ran and failed (a stopped VM, a missing file) is no
  outage.
- The index shows, for each file, the agent's last view in its context
  (`agentd/files.md`): `current` if the view's hash equals `sha256`,
  `stale` if not, empty if no view. `ls` has no hash: the index compares
  size and mtime, as the tracker's `check` does. The column is left out
  when no entry shown has a view.
- The index lists `../`, then the directories, then the rest, each by
  name; a Type column says `dir` (blue), `file`, `link` or `other`
  (gray).
- Shortcuts: `tools.workdir`, `state.md`, the files in the agent's
  current context. "Definition" links to the Harness page (M9). The bar
  holds the path, then "Go to:" and the links, then "Read only." in
  gray. "Files in context" is a table of the paths, each a link.
- The page's path is `/agents/<a>/context/files?path=<p>` from M9, and
  `/agents/<a>/children/<c>/context/files?path=<p>` for a child: the
  same reads on the parent's VM, with the child's views and its
  `state.md` as the shortcuts.

### Charts

Charts show the same values as the page's tables, over time
(`fleetd/dashboard-design.md`, "Charts": the components, the colors and
the rules for their text; L8). A page with charts has a range line under
its tabs or its heading: `Charts: last 14 d | all`, the query
`?days=<n>` (1 to 90) or `?days=all`, 14 by default (L14). A day is a
UTC day. A chart whose title names a fixed window ignores the range.

On `/`, `/inbox`, `/alerts` and `/events` the chart row is above the
page's list. On a primitive page it is under the tabs, above the page's
tables. On the Overview each primitive's cell has one small chart above
its table (L12).

| page | chart | kind | values | source |
|---|---|---|---|---|
| `/` | `Steps / day`, a column of the agents table | spark | model steps a day | `model_calls` |
| `/` | Model steps by agent and day | heatmap | model steps | `model_calls` |
| `/` | Tokens per day; Cost per day | columns, stacked by token kind; columns | tokens, USD | `model_calls` |
| `/` | Timeline | timeline, a lane an agent and one for fleetd | working spans, pauses, agentd down, kill switch, alerts, fleetd starts | the replicas; `fleet_events` |
| `/alerts` | Alerts by kind | ranked bars | alerts raised | `fleet_events` |
| `/alerts` | Time to ack | columns, by duration bucket | acked alerts | `fleet_events`, `alert_acks` |
| `/inbox` | Waiting by age | columns, by age bucket, stacked by state | waiting items, now | the replicas |
| `/inbox` | Received per day | columns, stacked by source | `inbox_received` | the replicas |
| `/events` | Events per day, by actor | columns, stacked by actor | fleet events | `fleet_events` |
| `/events` | Events by kind | ranked bars | fleet events | `fleet_events` |
| Overview, Context cell | Request bytes per step | line | request bytes of each model step | the replica |
| Overview, Model cell | Cost per call, last 50 | columns | USD | `model_calls` |
| Overview, Trigger cell | Inbox items per day | columns | `inbox_received` | the replica |
| Overview, Tools cell | Tool steps, top 4 | ranked bars | tool steps | the replica |
| Overview, Harness cell | working, paused, alert | timeline, three lanes | spans and alerts | the replica |
| Context | Request now, bytes | segmented bar by request part; two meters (to `compact_at`, to the model's maximum) | the "Request now" table's bytes; context tokens | the replica |
| Context | Request bytes per model step | line; a rule at each compaction | request bytes, in step order | the replica |
| Model | Last 50 model calls | two columns plots on one x: tokens stacked by kind, cost; a mark under a failed call | the Calls table | `model_calls` |
| Model | Seconds against output tokens, per step | scatter | duration, output tokens | `model_calls` |
| Model | Steps by model | ranked bars, ok and failed | model steps (a request whose body named no model is no model's step) | `model_calls` |
| Trigger | Inbox items per day | columns, stacked by source | `inbox_received` | the replica |
| Trigger | Wake decisions, all time | segmented bar (wake, defer, drop); columns of the delay from received to delivered | `wake_decided`; `inbox_received` to `inbox_delivered` | the replica |
| Trigger | Arrivals by weekday and hour, UTC | heatmap | `inbox_received` | the replica |
| Tools | Tool steps | ranked bars | tool steps by tool | the replica |
| Tools | Gateway calls | ranked bars, ok and failed | calls by tool | `gateway_calls` |
| Harness | Timeline | timeline, a lane a kind: working, paused, agentd down and start, definition load, compaction, alert, child start | the replica's events | the replica |
| Children | Steps per child, last n | columns; a mark under a child that did not end `done` | the Children table | the replica |

A working span is a run of model steps with no gap of more than 2
minutes. A chart and a table that show one measure read one view
(invariant 14). A child page has its parent page's charts over the
child's own data; a subsession with fewer than two model steps has none.

A chart read is bounded (`fleet::dashboard::charts`). A day series is
one row per UTC day of the range and per series, summed by SQLite over an
index or a projection: `model_calls` by `started_at` (model steps are
distinct `(agent, step_id)`, so a retried call is one step; a failed
call is a refusal or a status not 2xx), `fleet_events` by `ts` (an
index of its own), and a replica's `inbox` projection by its receipt
time, so no read walks a whole log, also for `all`. `all` starts on the
day of the fleet's first event, at most ten years back. A series by
source or actor is by family: the part before `:` (`slack:C1` is
`slack`, `dashboard:<email>` is `dashboard`). A per-step series (request
bytes, seconds against output tokens) holds the last 500 steps of the
range. Time to ack buckets the acked alerts raised in the range: under
1 minute, 10 minutes, 1 hour, 6 hours, 1 day, and longer; Waiting by age
buckets the items that wait now (pending and deferred) by the same
bounds, from the `inbox_status` index. Wake decisions count the
`wake_decided` events by verdict (the `events_kind` index) and bucket
the delivered items' delay from receipt to delivery: under 10 seconds,
1 minute, 10 minutes, 1 hour, 1 day, and longer. Arrivals are the
`inbox` projection's items of the range by UTC weekday (Monday first)
and hour. Steps by model, tool steps and gateway calls are one row a
name, ok and failed: a model step fails when none of its calls got a 2xx,
a tool step or gateway call when its outcome is not `ok`; one in flight
counts for nothing. Model and gateway reads are of the page's path itself
(by `model_calls_agent_time`, `gateway_calls_agent_time`); tool steps
are the replica's `steps` projection. Last 50 model calls and Cost per
call are the Calls table's rows. Steps per child are the Children table's
first 30 rows, in its order; a subsession that ended not `done` has the
mark, which the caption's note names (`red: ended, not done`). A timeline holds the last 1000 spans and 1000 marks of each lane in
the range, to now: working spans from each model step's start to its
completion, pauses from `agent_paused` to `agent_resumed` (one in force
at the range's start begins there), agentd down as the `down_ms` before
each `agentd_started`, the kill switch from `kill_switch_set` to
`kill_switch_cleared`, and marks for the other events. A mark links to
its event's page (`/agents/<a>/events/<seq>`, a child's under its own
path); a fleet event, which has no page, links to the Events page that
starts at it (`/events?before=<seq+1>#event-<seq>`). A `?days=` that
is no number is the default; a number is clamped to 1 to 90.

### Theme and layout

- One stylesheet, `/static/daffy.css`, built into the binary. Every
  person may read it, also on the 401 and 403 pages (`fleetd/auth.md`,
  "Answers"). System fonts only: Tahoma or Verdana for text, Courier New
  for log and code.
- Two themes, `dark` (default) and `light`, with the colors of the
  artboards' two themes (`MainLight`, `AgentLight`). The theme link sets
  the cookie `theme` (1 year, `SameSite=Strict`). It holds no other data.
  The 401 and 403 pages have the link too (`fleetd/auth.md`, "Answers").
- Below 700 px the same pages show fewer table columns, stack the
  columns, wrap long lines, and use buttons at least 40 px high. No page
  scrolls sideways, at any width (`fleetd/dashboard-design.md`,
  invariant 1). Two panes stand side by side only from 1084 px
  (`dashboard-design.md`, "Tokens"). The Fleet page keeps its summary (less replication),
  the kill switch and the fleet budget, and shows, in place of its open
  alerts, agents table and bulk buttons: "Open alerts (N)" with one line
  of the open codes' counts (`budget ×9, crash_loop ×4`) and a link to
  `/alerts` (nothing with none), "Need attention" (the red and
  yellow rows, each with its reason: the mark's reason, the time since
  the last contact of a `silent` agent, or the newest open alert),
  "Working" (the first 5 working agents, a wait on a down upstream among
  them: last event, cost 24h), and the count of the rest with a link
  "All N agents" that shows the hidden part. The agent Overview's
  summary keeps status, the wait's tries and next try, VM, seq, lag,
  cost and the marks' reasons, and its Control fieldset stacks under
  it, then the five cells ("Overview"). Its heading has the status, and
  the page ends with the send box `Message <a>` of the Trigger page
  ("The dashboard channel"); a send goes to the Trigger page.
- No request leaves fleetd's origin (`Content-Security-Policy`,
  `fleetd/auth.md`). Charts are in "Charts"; they need no script and no
  `style` attribute, so the policy stays as it is.

### Look

Each page looks like its artboard in `dashboard-mocks/`: the mocks the
operator approved, as HTML in the markup of the design system's
components. Their `daffy.css` is the dashboard's own, byte for byte (the
fleetd test `the_artboards_stylesheet_is_the_dashboards` fails on a
drift), with `<html data-theme>` set from an artboard's `theme` as fleetd
sets it. `canvas.json` gives each artboard's size.

The artboards hold short values. How a page is laid out, and how a value
of any length wraps, clamps or pages, is in `fleetd/dashboard-design.md`:
its tokens, layouts, components and content kinds. A page is built only
from those components. Where an artboard and that file disagree, that
file wins (L1), and the artboard is brought in line (daffy-5b01aa).

| page | artboard |
|---|---|
| `/` | `Main`, `MainLight`; below 700 px `PhoneFleet`, `PhoneFleetLight` |
| `/agents/<a>` | `Overview`, `OverviewLight`; below 700 px `PhoneAgent`, `PhoneAgentLight` (M9: with the five cells under the Control fieldset) |
| `/agents/<a>/context` | `Context` |
| `/agents/<a>/model` | `Model` |
| `/agents/<a>/trigger` | `Trigger` (its inbox parts as `AgentInbox`) |
| `/agents/<a>/tools` | `AgentTools` |
| `/agents/<a>/harness` | `Harness` (its definition part as `Definition`) |
| `/agents/<a>/log` | `Agent`, `AgentLight` |
| `/definitions` | none: a data table in the look of `Main`'s agents table |
| `/agents/<a>/context/files?path=<p>` | `Files` |
| `/agents/<a>/events/<seq>` | none: the raw block under a log line of `Agent` |
| `/agents/<a>/children` | `Children` |
| `/agents/<a>/children/<c>` | `ChildOverview` (a lost subsession) |
| `/agents/<a>/children/<c>/harness` | `ChildHarness` (a subsession's narrowed definition) |
| `/agents/<a>/children/<c>/log` | `Child` (a lost subsession) |
| the other child pages | the agent's artboard of the same page, with the child's head and no form |
| `/agents/<a>/children/<c>/events/<seq>` | none, as `/agents/<a>/events/<seq>` |
| `/inbox` | `FleetInbox` |
| `/alerts`, `/events` | `Alerts` (alerts, then fleet events) |
| the 401 and 403 pages | `Login` |
| the procedures pages (M10) | `/procedures/<p>` beside `Definition` (its editor, diff and versions); the others in the same look |

Presentation only. A page shows the data and actions of this spec in the
artboard's look. An element of an artboard with no source in "Sources"
or no row in "Actions" (filters the page does not have, summary fields
fleetd does not read, buttons for actions fleetd lacks) is left out, not
built. Adding one is a change to this spec first.

`cargo xtask dash-shots` renders each page of a fixture fleet beside its
artboard, as PNGs, with headless Chrome (or `CHROME=<binary>`, which may
be the Docker wrapper `dash-audit` takes), into
`target/dash-shots/index.html`. `dashboard-mocks/shots.json` pairs the
pages with the artboards; the fixture is the fleetd test
`tests::dash_shots`, which also checks in every run that each of those
pages renders. Its `planned` list holds the rows of pages not built
yet (M9), each with the seed that builds the page and, where it moves
an M4 page, the row it replaces; that seed moves its rows into `shots`.
Neither the test nor `dash-shots` reads `planned`. `dashboard-mocks/support.js` renders the artboards from
disk. dash-shots is a review tool, never a gate: it needs a local Chrome.

### Procedures (M10)

The pages of `fleetd/procedures.md`, "Dashboard" (daffy-495273). The
reads are `daffy_core::fleet::procedures`, as `daffy proc`'s.

- `/procedures`: one row per procedure not deleted: name, version,
  enabled, triggers (`manual` with no other), the next scheduled fire
  (none while disabled), the last run, the cost of its runs' model calls
  in the last 24 h (`model_calls` of `run-<id>` and its call paths;
  `-` without the proxy's table), the description;
  then the 20 newest runs of every procedure.
- `/procedures/<p>`: a breadcrumb (Fleet > Procedures > `<p>`), the
  heading `Procedure: <p> — <description>` and the menu Editor | Runs; a
  summary (latest version, saver, enabled, next fire, last run); Run with
  optional JSON args, Enable or Disable, Delete; the editor as the
  definition editor's (Validate, Save as v`n+1` with `base`, the draft
  kept on a refusal, CRLF saved as LF, the diff from a stale `base` with
  the meta fields that changed); under them in the main column the
  versions, newest first, each with its saver, comment and Revert,
  `dashboard.page_rows` a page (`?before=<version>` pages back, as the
  Harness page's versions); beside them each trigger,
  each schedule entry with its next fire, the caps, and last the latest
  meta with its defaults (closed: `export const meta` and its size); Delete
  is red and on its own line under Run and Enable; the caps with their form (`POST /procedures/<p>/caps
  {daily, models}`, as `daffy proc cap` through the same parse and
  core `set_caps`, by `dashboard:<email>`: daily USD or `off`, models
  ids separated by commas or `any`, an empty field leaves its cap; 303
  to the page, a refusal 409 with its box above the editor); the trigger
  tokens (`proc-tokens`, as `daffy proc token ls`): each by its prefix
  and an ellipsis, created, by, live or revoked (when, by whom). Names
  only: fleetd keeps no token's text (`fleetd/procedures.md`, "Trigger
  URL"), so the page cannot show one. They are added and revoked with
  `daffy proc token add|rm`, never from the page.
- `/runs/<id>`: the error box of a failed or cancelled run; status,
  version, trigger and actor, queued, started, ended, duration, epoch,
  depth, the run it forks, its cost (`runs.cost_micros`, the budgets');
  Cancel while queued, starting or running, Resume when failed or
  cancelled with a resumable code, Fork (after the last call, or a
  journal row's `fork` from that call) once ended, with an optional
  version; the journal of the current epoch (number, kind, name, state,
  outcome with its error code in red and its message under it, the row
  red (`bad`), duration, pass, cost from the proxy's rows
  of the call's paths, a copied call's run, the tries; an agent call
  links each try's log page at the run's epoch); after a restart, the
  earlier epochs' agent calls (`earlier`, the newest epoch first: epoch,
  number, name, state, and a link to each try's log page, so a call the
  current epoch has not reached again stays one click away); the run's own log lines
  (`run_logs`, the newest 500, oldest first: time, pass, calls answered,
  stream, line; `err` red, the cut marker bold red, a note naming
  `daffy proc logs <id>` when earlier lines exist); the result, the input;
  each pass with its VM, runtime, start, last heartbeat, end and VM
  removal.
- `/runs/<id>/calls/c<n>-<k>` (`e<epoch>-c<n>-<k>` from epoch 2, the
  call's `RunPath` after `run-<id>/`): the call's log page. The run's
  breadcrumb (… > `#<id>` > `call <n> try <k>`), the call's menu Log |
  Context | Model | Tools (its only tabs: the run's place is in the
  breadcrumb), then its summary (`call-summary`): call `n` and
  its name, try `k` of its tries with a link to each other try, its state
  and outcome with the error code, the run's status, its cost, and the
  replica's path; then the newest `dashboard.page_events` events of
  `replicas/<path>.db` as log lines, each linking its event page. The
  entry is the one of the try's epoch's journal: an earlier epoch's
  entries stay after a restart. A try of an earlier epoch adds an Epoch
  row (`<e> of <current>: the run restarted since`) with the current
  epoch's entry `n` under it in amber: its state and a link to its last
  try, or `no call <n> yet`. A call not in its epoch's journal, not an
  agent call, or an epoch past the run's is the 404 page.
- `…/context`, `…/model`, `…/tools` under a call's log page: the agent's
  Context, Model and Tools pages for the call, under the call's head and
  menu. agentd makes a call's log whole as a subagent's
  (`core/procedure.md`, `agentd proc-call`), so they read it as a child's pages read a
  subagent's (`Subject::call`: the run's reserved agent name `run-<id>`,
  the call as its child): its replica, its definition (the last
  `definition_loaded`), the `model_calls` and `gateway_calls` rows of its
  path. A call has no files page (its VM is gone), so Context's paths are
  text; no grants (K7), so Tools shows none; no form, so where the
  agent's page has one it says `Read only: an agent call has no form; act
  on run #<id>.` with a link to the run's page. Each has its stream, as
  the agent's page, on the run's replicas. Trigger and Harness are not
  among them: a call's trigger is its prompt (the log's first item) and
  its definition is the Context and Model pages' fields.

Each page's stream wakes on `fleet.db` and every replica and replaces
the parts below the heading; the editor's draft is never replaced. A
procedure may be named `stream`: `/procedures/stream` is the list's
stream for an `EventSource` (`Accept: text/event-stream`), else that
procedure's page.

### NixOS options

Options of the fleet role (`fleetd/supervision.md`, "NixOS options"). No
definition field: the page is the operator's, not the agent's.

| option | default | meaning |
|---|---|---|
| `daffy.fleet.dashboardPageEvents` | `200` | `dashboard.page_events`: log lines per page |
| `daffy.fleet.dashboardPing` | `15s` | `dashboard.ping`: SSE keep-alive |
| `daffy.fleet.dashboardFileMax` | `256KB` | `dashboard.file_max`: bytes of one file the page shows |
| `daffy.fleet.dashboardDirMax` | `1000` | `dashboard.dir_max`: entries of one directory |
| `daffy.fleet.dashboardClampLines` | `12` | `dashboard.clamp_lines`: lines of a long text before `show all`, 3 or more (`dashboard-design.md`, "Settings") |
| `daffy.fleet.dashboardPageRows` | `50` | `dashboard.page_rows`: rows a page of a table of messages or versions (daffy-14e7f5, daffy-88506b) |
| `daffy.fleet.dashboardJsonCollapse` | `1KB` | `dashboard.json_collapse`: a JSON value larger than this is closed (daffy-aa14ca) |
| `daffy.fleet.dashboardMaxText` | `64KB` | the longest message from the send box |
| `daffy.fleet.chatMaxText` | `64KB` | `chat.max_text`: the longest message a chat post accepts (`fleetd/chat.md`, "post") |

Auth options: `fleetd/auth.md`.

### Tools

M5 (`fleetd/gateway.md`). The Tools page:

- Backends: one row per backend: name, URL, tool count, `refreshed_at`
  (age), Refresh and Remove buttons on one line. A backend whose last
  refresh failed is a `bad` row, and its error is an alert above the
  table (`Refresh of backend <b> failed: <error>`, a notice to act on),
  not a column, which would leave the URL too little room. Under
  it, the add-backend form (name, URL) with the hint: make the
  `http-proxy` integration with the credential first, with the exe.dev
  CLI.
- Catalog: a search box (the gateway's BM25 search) and one row per tool:
  name, the first line of its description, mode (`ro` in green for MCP
  `readOnlyHint`, `rw` in amber), `gone` in gray, and the agents that
  have it granted. A row opens to the full description and input schema.
  The rows are grouped by backend: a fold (`details.more`, open) a
  backend, summary `<backend> (n tools)`, the backends in the order of
  each one's first tool (by name; under a search the best match's
  first). The heading counts the tools shown ("Catalog (N tools matching)" under
  a search); the box's placeholder says what it searches.

The Agent: tools page:

- Grants: one row per grant row: pattern, granted by and when, or revoked
  by, when and why (the Reason column only when a row is revoked).
  Granted rows have an Action column with a closed "Revoke…" that opens
  to the form (reason required).
- Grant form: a pattern, with the catalog as a picker (each tool and each
  `<backend>.*`).
- Calls: the agent's last 50 `gateway_calls`: time, `Step #n` (the step
  linking its event page), tool, outcome, duration.
- Recent tool steps: each with its Detail, the call's first line cut to
  80 characters (the whole as its title), as `daffy log` shows it.

Both pages update live like the others (`Live updates`): a grant,
revoke, refresh or call wakes the open pages of that agent and `/tools`.

## Functions

In `fleetd`, module `features/dashboard`. The handlers only render and
translate. The logic is in the core functions that `daffy` also calls.

- `fleet_view() -> FleetView`, `agent_view(a) -> AgentView`: read the
  sources in "Sources". No writes.
- `log_page(a, filter, before) -> Vec<LogLine>`: from the replica.
- `transcript(a, before, limit) -> Transcript`: one page of messages and
  the total, from the replica.
- `send(a, user, msg_id, text) -> Result<(), SendRefusal>`.
- `stop(a, by, reason)`, `start(a, by)`: "Kill and start".
- `clear_poisoned(a, step_id, by) -> Result<(), ClearRefusal>`.
- `ack(alert_seqs, by, note)`.
- `stream(page, cursor) -> impl Stream<Item = Patch>`.
- `files_ls(a, path)`, `files_cat(a, path)`: through `daffy-exe-api`.

The primitive pages (M9) read through pure functions in `daffy-core`,
module `fleet::dashboard` (V5): no IO but the replica and `fleet.db`
handles they get, no clock but the `now` they get. One set serves an
agent and a child, and later a procedure's agents.

- `Subject { agent, child: Option<ChildPath> }`: whose pages. Its
  `path()` is the `model_calls`/`gateway_calls` key (`pm`,
  `pm/lead`, `pm/sub-40`); its replica is the agent's or the child's.
- `primitive_of(field) -> Option<Primitive>` and `fields(def, latest,
  Primitive) -> Vec<FieldRow {field, value, default, latest}>`
  ("Definition fields").
- `effective(subject, replicas) -> Effective {text, def, base:
  Option<(AgentName, version)>, narrowed: Vec<Narrowed {field, base,
  value}>}`: the running definition, or a subsession's narrowed one
  ("Child pages").
- `context_view(replica, def) -> ContextView`, `model_view(replica, db,
  subject, def, now) -> ModelView`, `trigger_view(replica, def, now) ->
  TriggerView`, `tools_view(replica, db, subject, def) -> ToolsView`,
  `harness_view(replica, db, subject, def, status) -> HarnessView`: the
  data of each page's parts, as above.
- `overview(views) -> Overview`: the cells' facts, from the five views,
  so the Overview and the pages cannot disagree.

## Invariants

1. Every action writes its `fleet_events` row before it takes effect, as
   the `daffy` command of the same action does.
2. A `GET` changes nothing (`fleetd/auth.md`, invariant 4).
3. A new replica event is in every open stream of its agent's pages
   within 1 s of the replica commit.
4. A message sent from the page reaches the agent's inbox at most once.
5. No dashboard action writes to an agent's log. Only agentd does, after
   a command or an inbound item.
6. The dashboard never writes a file on an agent VM.
7. A resume by the operator never runs while the kill switch is on, or
   while the agent is held or stopped.
8. Each page renders with no script.
9. Every field of `agentd/definition.md`, "Fields", is in exactly one
   primitive's "Definition fields" table (M9).
10. A child page has no form, and links to its parent's pages only in
    its breadcrumb and its `Read only` lines (M9).
11. A child page shows the child's own data: its replica, its path's
    `model_calls` and `gateway_calls`, its own definition or, for a
    subsession, the parent's at the spawn step as narrowed (M9).
12. Each old URL of "Old URLs" answers 301 to its new page with its
    query (M9).
13. The Overview's cells and the primitive pages show the same values
    for one replica seq: both come from the same views (M9).
14. A chart and the table of its page show the same values for one
    replica seq and one `model_calls` state: both read one view. A
    chart read is a `GET` and changes nothing.

## Failures

| Failure | Behavior |
|---|---|
| Replica behind | The page shows the lag and the time of the last event. The data is the replica's, never a guess. |
| `daffy-exe-api` down | The files page shows `exe_api_down` and its hint, and raises the alert as the watch does: one row per outage. Kill and start fail with the error. The hold of a kill still applies. Other pages work. |
| Agent VM down | The files page shows the VM state. The log and the inbox show the replica. |
| File larger than `dashboard.file_max` | The first `file_max` bytes, and `truncated` with the size. |
| Stream drops | `live: disconnected`. `EventSource` reconnects with `Last-Event-ID`. No event is lost or shown twice. |
| Save with a stale `base` | 409 with the diff. No row. The text stays in the editor. |
| A write of `fleet.db` fails on Save or Revert | 500: the error box. No row. |
| agentd down when a command or a message is sent | The row waits. agentd applies it when it polls. The page shows the command as queued. |
| A child with no replica (a subsession killed before its log was whole, `core/children.md`) | Its pages show its row of the Children table and `no log: it was stopped before its log was whole.` No 404. |
| A subsession's base definition is not in the parent's replica | The Harness page's error box names the spawn step; the other pages show the replica. |
| The Context page's `build` fails on the replica (a blob missing) | The error box names the seq and the hash; the other parts of the page render. |
| Clear on a step that is not poisoned | 409: `step <s> of <a> is not poisoned. Poisoned steps: <list>.` |

## Tests

M4 "done when" maps to these tests. Each runs against a fake agent that
pushes to a real fleetd, unless marked **live**.

- Given the fleet page open, when an agent appends an event, then the
  page shows it within 2 s, and the row shows the new `replicated_seq`
  (M4 test 1; **live** also).
- Given 24 agents, then the fleet page shows 24 rows, with `crash_loop`
  above `held` above `working` above `idle`.
- Given three open `budget` alerts of `pm`, one of `ci` and a `disk_low`
  of the fleet, then the fleet page's Agents heading is above Open alerts,
  and Open alerts has three rows, newest first: `pm`'s with `budget ×3`,
  the newest text and `Ack 3` posting the three ids. On a phone the
  line reads `budget ×4, disk_low` with a link to `/alerts`. A URL in an
  alert's text is a link on both pages.
- Given a fleet budget of $100.00, then the Cost tile's meter has
  `of $100.00 budget` under it.
- Given an edit on the definition page, when the operator saves, then
  `definition_versions` has `v<n+1>` with `saved_by` `dashboard:<email>`,
  and the agent's log has `definition_loaded` with `v<n+1>` (M4 test 2).
- Given a save with `base` = 4 when the latest is 5, then 409, the diff
  from 4 to 5, and no row.
- Given a `fleet.db` that refuses the insert, when the operator saves or
  reverts, then 500 with the error box, not 409, and no row (M4;
  `tests::editor`).
- Given a procedure's editor, when the operator saves from the latest
  `base`, then the next version with `saved_by` `dashboard:<email>`; from
  an older `base`, then 409, the diff and the draft on the latest; Revert,
  Disable and Delete act as `daffy proc` (M10; `tests::dash_procs`).
- Given a queued run, then `/runs/<id>` shows it with Cancel; Cancel ends
  it `cancelled` and a second Cancel gives 409; Fork at 1 makes the next
  run, forked from it; Fork past its last call + 1 gives 409 (M10).
- Given a run with console lines (one `err`, one with `<`), then its page
  shows them escaped, the `err` one red; given the run at epoch 2, then
  each try links `/runs/<id>/calls/e2-c<n>-<k>` with that path's cost, the
  page answers, and `e3-…` and `e1-…` are 404 (M10;
  `tests::proc_shots`).
- Given an agent with `dashboard` enabled, when the operator sends `hi`,
  then the agent's log has `inbox_received` with source `dashboard` and
  sender the operator's email. When the agent sends to `dashboard`, then
  the transcript shows the reply (M4 test 3).
- Given one form posted twice, then the agent's log has one delivered
  item, and one `wake_decided{Drop}` for the duplicate.
- Given an agent without `dashboard` in `channels.enabled`, then the send
  box is disabled, and a post gives 409 with the fix.
- Given Pause, then the agent's log has `agent_paused{by: Operator}`
  whose reason names the actor. Given Resume, then `agent_resumed{by:
  Operator}` (M4 test 4).
- Given Kill agent, then the status is `stopped`, agentd is inactive, no
  `agent_down` is raised, and model calls are refused. Given Start agent,
  then agentd runs, and the hold is gone (M4 test 4; **live**:
  `vm-live --destructive` dashboard-stop).
- Given the kill switch set from the page, then every agent is paused by
  `Fleetd`, and no model call or new tool step starts (M4 test 4).
- Given the kill switch on, then Resume is refused with the fix.
- Given a poisoned model step, when the operator clears it, then the
  agent's log has `agent_resumed{by: Operator}`, and the alert is
  acknowledged. Given a poisoned tool step, then only the alert is
  acknowledged (M4 test 5).
- Given `/agents/pm/files?path=/home/agent`, then the page lists the
  directory as user `agent` sees it, and has no form that writes (M4
  test 6; **live**: `vm-live` dashboard-files).
- Given a path with `'; rm -rf /'`, then `daffy files` gets it as one
  path and answers `not found`.
- Given `daffy-exe-api` does not run a `daffy files` call, then the page
  shows `exe_api_down`, and fleetd has one `exe_api_down` alert row per
  outage, not one per page view (`tests::files`).
- Given a file the agent read and then changed outside its steps, then
  the index shows `stale` for it.
- Given a stream that reconnects with `Last-Event-ID: 40`, then it gets
  the events after 40 once each.
- Given the pages with scripts off, then each page renders, and each
  form posts.
- Given a grant from `/agents/pm/tools`, then the agent's next
  `search_tools` shows the tool `granted`, and `fleet_events` has
  `tool_granted` by `dashboard:<email>`.
- Given a revoke with an empty reason, then 409 names the field, and the
  grant stays.
- Given a backend URL `https://example.com/mcp`, then Add backend answers
  409 with the integration hint.
- Given an agent with a running subsession, a done one, an ended
  subagent and a lost subsession, then `/agents/<a>/children` shows each
  with its status, kind, model and cost, and each child's page shows its
  steps; the lost one's page names its last committed step (M7
  done-when 8; **live** `child-trace`).
- Given Kill agent on an agent with children, then its child units are
  stopped, and their calls are refused. Given Start agent, then its
  subagents run again, and each stopped subsession has a `lost` item.
- Given an open `budget` alert about `pm/verifier`, then the Agent cell
  links to `/agents/pm/children/verifier` (daffy-8771).

M9 (milestones.md, "M9: primitive pages"):

- Given the "Fields" table of `agentd/definition.md`, then
  `primitive_of` gives each field exactly one primitive, and the map
  has no other field (core test; M9 done-when 2).
- Given pm in the fixture, then `/agents/pm` has five cells, each with
  a link to its page, and each of the five pages answers 200 with no
  script; each page's "Definition fields" table holds exactly its
  primitive's fields (fleetd test; M9 done-when 1, 2).
- Given a definition saved but not loaded that changes `model`, then
  the Model page shows the new value amber beside the running one, and
  the Context page names `model` under "Next compaction".
- Given the Context page of a replica, then its parts are the bytes that
  `build` gives at the head, and its total is `context::size()` (core
  test; M9 done-when 3).
- Given an open Trigger, Model, Tools and Harness page, when the replica
  gets an `inbox_received`, a `model_calls` row, a `step_started` and
  a `hook_verdict`, then each page shows its change within 2 s (fleetd
  test; M9 done-when 4).
- Given a subagent, a running subsession, a done one and a lost one,
  then each has seven pages from its own replica; none has a form; a
  forked subsession's Harness names pm's version and narrows
  `tools.enabled`; a fresh one with a `model` narrows `model` and
  `provider.upstream`; no link leads to pm's `state.md` or definition
  but the `Read only` lines (fleetd test; M9 done-when 5).
- Given each row of "Old URLs", then a GET answers 301 to the new path
  with the query, and an old stream answers 204 (fleetd test; M9
  done-when 6).
- Given the fixture fleet, then every page of "Primitive pages" and
  "Child pages" is a row of `shots.json` (M9 done-when 7).
- **live** `vm-live` `dashboard-primitives`: daffy-pm's Overview and
  five pages answer 200, and their running version, model, pending
  items and `agent_seq` equal its replica's; `child-primitives`: the
  same for one running or ended child of daffy-pm (the first `daffy
  fleet children` lists; none: a skip), with no form and no link to
  pm's `state.md` or definition but the `Read only` lines, and its pages
  read its own replica: its Log ends at the seq its Harness says the
  replica holds (M9 done-when 8; `xtask/src/live/primitives.rs`).

## Config

No definition fields. The options of the fleet VM are in "Data", "NixOS options".

## Not in scope

- A terminal in the page (post-MVP, `agentd/vm.md`).
- Writing files on an agent VM.
- Actions on a child from its own pages: the operator acts through the
  parent (A14 as amended by V3).
- A chart library, or a chart that needs script (L8 amends P2).
- Charts of one agent against another by hue, and a chart the operator
  builds or saves.
- Resolved alerts: an alert is open or acknowledged.
- Adding or removing an agent, Slack install, deploy: `daffy` on the
  fleet VM.
- Web chat's data, routing, attachments and redaction: `fleetd/chat.md`.
- Making the exe.dev integration of a backend: the exe.dev CLI holds the
  secret (`fleetd/gateway.md`, "Dashboard").
