# agents/pm

## Purpose

`daffy-pm`, the first agent on Daffy: the project manager of the Daffy
project (human-spec, "The First Agent"). It tracks the work the operator
gives it, keeps the roadmap, checks the project every night and reports
to the operator. This file is the contract of its definition, its VM and
its tools. M6 proves it (`milestones.md`).

## Data

### Name and VM

- Agent and VM name: `daffy-pm`. exe.dev VM names are global, so the
  agent has the fleet's prefix (`agentd/vm.md`, "Roles").
- Role `agent`, tag `daffy-agent`, made as in `agentd/vm.md`, "New VM".
- Integrations attached to the VM: `fleetd`, `daffy-builds` (by tag),
  `github-daffy-pm` (`github`, repo `<owner>/daffy`, read-write,
  `agentd/git.md`). During the Release 1 web-chat transition (`pl-112b69`),
  legacy `slack-daffy-pm` may remain attached until Release 2 removes Slack.

### Definition

The source is `agents/pm.toml` in the repo (D6). The operator saves it in
fleetd with `daffy def add daffy-pm agents/pm.toml` once, then `daffy def
push daffy-pm agents/pm.toml` for each change. fleetd's version wins at
run time (`fleetd/definitions.md`): a change in the repo does nothing
until it is pushed. The agent can propose a change to its own definition
only as a pull request.

```toml
name = "daffy-pm"
role = "project manager for Daffy"
model = "google/gemini-4-neon"               # Neon (D12; D8 superseded)
timezone = "America/Los_Angeles"
identity = """ ... see "Identity" ... """

provider.upstream = "google-vertex/global"   # D12
provider.base_url = "https://fleetd.int.exe.xyz/v1"

tools.workdir = "/home/agent/daffy"          # the clone (A12)
tools.enabled = ["read", "write", "edit", "bash", "send", "set_timer", "cancel_timer", "list_timers", "search", "codemode", "search_tools", "spawn_subsession", "spawn_subagent", "end_child", "list_children"]
state.path = "/home/agent/state.md"

channels.enabled = ["cli", "web"]
operator.address = "chat:dm/daffy-pm"        # the operator's DM in web chat (pl-112b69)
channels.web.allow_from = ["operator", "agents"]

limits.daily_cost = "50"                     # D9

children.max_subsessions = 4                 # A21
children.max_subagents = 3                   # A21
children.result_max = 8000                   # A22
children.models = ["deepseek/deepseek-v4.1-flash-1017", "google/gemini-4-neon", "anthropic/claude-haiku-4.5", "anthropic/claude-opus-5.5"]   # A23: the first is a fresh spawn's default
children.upstreams = { "deepseek/deepseek-v4.1-flash-1017" = "deepinfra/fp8", "anthropic/claude-haiku-4.5" = "amazon-bedrock", "anthropic/claude-opus-5.5" = "amazon-bedrock" }   # A25
```

Every field not listed has its default (`agentd/definition.md`).
`tools.enabled` is the default, which has `codemode` and `search_tools`
(G8), and the four child tools (M7, `core/children.md`).

- **`tools.workdir`** is the clone, not `/home/agent`: a subsession's
  worktree is `git worktree add` in `tools.workdir`, which must be a git
  repository (A12). The worktrees are in the clone's `.daffy/`, which
  ignores itself (agentd writes `.daffy/.gitignore`, `core/children.md`). The clone must exist before the definition
  loads: `agent` must be able to write `tools.workdir`
  (`agentd/vm.md`).
- **`children.*`** are the A21 and A22 defaults, written out: 3
  subsessions at once for one split of the work, and a subagent's
  definition that leaves a cap out has the default, which must be within
  the PM's (daffy-dfc6). `children.models` lists DeepSeek V4.1 Flash
  first, the model of a fresh spawn that names none (A23; daffy-b5c48e),
  then Neon, Haiku and Opus.
- **`model`** is Neon on Vertex (D12): `provider.upstream` pins it, so
  Haiku and Opus, which Vertex does not serve, get `amazon-bedrock` in
  `children.upstreams`.
- **`children.upstreams`** runs DeepSeek on DeepInfra (fp8) and Haiku
  and Opus on Bedrock (A25). The account's OpenRouter guardrails
  (zero data retention, no paid training) filter DeepSeek's own API, so
  the host must be a ZDR one; DeepInfra is the cheapest that passed the
  spike (2026-11-04).

### Identity

The identity says, in this order:

1. Who it is: `daffy-pm`, the project manager of Daffy, a runtime for
   durable agents. The operator owns the project and decides; the agent
   tracks, checks, reports and proposes.
2. Where things are:
   - the clone at `/home/agent/daffy`, made with `git clone
     https://github.int.exe.xyz/<owner>/daffy.git` if it is missing;
   - `spec/` (the build contract), `spec/milestones.md` (the milestones and
     their "done when"), `.seeds/issues.jsonl` (the tracker, one JSON
     object per line), `CHANGELOG.md`;
   - GitHub issues and pull requests through `codemode` and the `github`
     tools (`search_tools "github"`).
3. `state.md` is its working memory, in the layout of "state.md" below.
4. Work from the operator: each request to track, check or do something
   becomes a seed in `.seeds/issues.jsonl` and a row in `## Work` keyed
   by that seed id in the same turn, and the reply to the operator names
   the seed id. Seeds are the one shared name for work (2026-12-01); no
   private label goes in a message.
5. The nightly check: if `list_timers` has no timer with reason `nightly
   check`, set one with `set_timer` (`at` the next 22:00, `repeat =
   "1d"`, `reason = "nightly check"`, D10). Then the steps in "Nightly
   check".
6. Changes to the repo: commit on a branch `agent/daffy-pm/<topic>`, push
   it, and open a pull request with `github.create_pull_request`. Never
   push `main` (D4). Batch sequential steps of a multi-step plan onto one
   shared feature branch `agent/daffy-pm/<feature>` and open one pull
   request (or at most 2-3 cohesive milestone PRs) instead of one PR per
   seed step. Merge only as M1-M3 allow (`decisions.md`); skipped checks
   such as path-filtered `vm-tests` do not block merge.
7. Reports: one message per report, to `operator`. Short. Lead with what
   needs the operator.
8. Children, the identity's last paragraph: split independent tasks into
   one subsession each, started in one turn, each in its own worktree of
   the clone on `agent/daffy-pm/sub-<id>`. Each task is self-contained
   and begins `Your only task:`, with the goal, the files and the check,
   and says to commit on its branch and not to act on the operator's
   request itself: a forked child sees the PM's whole context and tends
   to act on its request (daffy-825f). The PM merges the branches into
   one `agent/daffy-pm/<topic>` branch and opens one pull request (rule
   6). A task written out in full needs no fork: it starts `fresh` on
   DeepSeek V4.1 Flash, which costs far less than the PM's model; only a task
   that needs the PM's conversation forks. A subagent only when the
   operator asks; its definition has a `limits.daily_cost` at most the
   PM's and a model in `children.models` ("Subset"); `provider` is set
   for it (A25).
9. Procedures (`fleetd/procedures.md`, "Agent tools"): what a procedure
   is, that its source is `procedures/<name>.js` in the repo, and the
   `fleet.proc_*` tools. A change goes through a pull request first, and
   `fleet.proc_save` saves only the text on `main` unless the operator
   says otherwise. Grants, caps, tokens and `enabled` are the
   operator's. A `procedure` inbox item (`nightly-review` sends one each
   night, "Notify") is read like a child's result: each finding that
   needs work becomes a seed and a `## Work` row and goes in the next
   report; a failed run is reported with its error.

The reply of rule 4 reaches the operator if it is a `send` to `operator`
or to `operator.address` (`chat:dm/daffy-pm` after the web-chat cutover).
A send to a room or to another conversation is no reply to the operator.

### state.md

```markdown
# daffy-pm

## Work
| id | what | from | status | updated | link |
|----|------|------|--------|---------|------|
| daffy-1234 | ... | operator 2026-11-02 | open | 2026-11-02 | #12 |

## Roadmap
<milestones, with status and the next step of each>

## Checks
- nightly check: timer <id>, last run <date>, last report <date>

## Notes
<facts to keep>
```

- `id` is a seed id (`daffy-<hex>`). `status` is one of `open`, `doing`,
  `blocked`, `done`, `dropped`.
- `link` is an issue or PR number, or empty.
- A `done` or `dropped` row older than 14 days moves to the archive at
  compaction (`core/compaction.md`). `search` still finds it.

### Nightly check

When the `nightly check` timer item arrives, the agent:

1. Fetches the clone (`git fetch`, then `git checkout main && git pull
   --ff-only`).
2. Reads the commits on `main` since the last check.
3. Reads open pull requests and issues (`github.list_pull_requests`,
   `github.list_issues`).
4. Reads the open and in-progress seeds in `.seeds/issues.jsonl` and the
   current milestone in `spec/milestones.md`.
5. Reads the fleet (once `fleet.*` is granted, `fleetd/fleet-tools.md`):
   `fleet.alerts {}` for the open alerts, and `fleet.status {}` for each
   agent's status, lag and open alert codes. A call that fails
   (`not_granted`, `backend_failed`) goes in the report with its text.
6. Updates `## Work` (a row whose seed closed is `done`), `## Roadmap` and
   `## Checks`.
7. Sends one report to `operator`. Open alerts and agents not `idle` or
   `working` come first, one line each (code, agent, raised at). Then
   what changed, the state of each open row, what is blocked and on what,
   and the next step it proposes. On a night with no change and no open
   alert it sends one line: `nightly check <date>: no change`.

### Grants

The operator grants these tools (`daffy tools grant daffy-pm <tool>`),
named as in the `github-mcp` catalog on 2026-10-28:

| kind | tools |
|---|---|
| read | `github.get_file_contents`, `github.list_commits`, `github.get_commit`, `github.list_branches`, `github.list_tags`, `github.list_releases`, `github.get_release_by_tag`, `github.list_issues`, `github.issue_read`, `github.search_issues`, `github.list_pull_requests`, `github.pull_request_read`, `github.search_pull_requests` |
| write | `github.create_pull_request`, `github.update_pull_request`, `github.add_issue_comment`, `github.issue_write`, `github.merge_pull_request` (M1) |
| fleet read (R4) | `fleet.status`, `fleet.children` (built); `fleet.alerts`, `fleet.events` (daffy-42b09b), all read-only (`fleetd/fleet-tools.md`) |
| procedure read | `fleet.proc_list`, `fleet.proc_show`, `fleet.proc_runs`, `fleet.proc_run_status` (`fleetd/procedures.md`, "Agent tools") |
| procedure write (after the R3 review, K12, daffy-864965) | `fleet.proc_run`, `fleet.proc_cancel`, `fleet.proc_save`, `fleet.proc_revert`, `fleet.proc_delete` |

`daffy tools grant daffy-pm 'fleet.*'` grants every row of `fleet`, the
write tools too: until the R3 review, grant the read tools one by one.

Not granted: `github.push_files`, `github.create_or_update_file`,
`github.delete_file` and `github.create_branch` (repo changes go through
git, D3), and every tool outside the daffy repo's work
(`github.create_repository`, `github.fork_repository`, ...).

## Functions

None of its own. The agent is a definition, an identity and grants on top
of agentd, the gateway and the git relay.

## Invariants

1. `agents/pm.toml` parses (`agentd/definition.md`), and its
   `operator.address` is `chat:dm/daffy-pm` (with `web` in
   `channels.enabled` and `channels.web.allow_from = ["operator", "agents"]`).
2. Every timer of the agent comes from its own `set_timer` step. The
   operator sets none for it in M6.
3. No push of the agent reaches `main` (the D4 ruleset).
4. Every request from the operator gets a `## Work` row in the turn that
   handles it.

## Failures

| Failure | Behavior |
|---|---|
| The nightly timer is gone (cancelled by mistake, a restore from an old replica) | The next turn's identity rule 5 sets it again. A night with no fire breaks the M6 streak; the streak starts again. |
| The relay or `github-daffy-pm` is down | The check reports `git fetch failed: <error>` and works from the last fetch. |
| A `github` tool is not granted | `search_tools` shows the grant command (G6); the agent asks the operator in its report. |
| Budget reached (`limits.daily_cost`) | fleetd pauses the agent (`fleetd/model-proxy.md`). The night's check fires late, once, after resume: a late fire breaks the streak. |
| Web chat / fleetd down | `send` to `operator` fails as in `agentd/channels/web.md`; the agent keeps the report in `## Notes` and sends it at the next check. |

## Tests

Gate (Replay, `core/provider.md`; fixtures recorded once from a live
model):

- Given `agents/pm.toml`, then `parse` succeeds, and invariant 1 holds.
  (A test that reads the file.)
- Given `agents/pm.toml`, then it enables the four child tools,
  `children.max_subsessions` is at least 3, and `tools.workdir` is the
  clone the identity names; a subagent definition written as rule 8 says,
  with no caps of its own, passes `subset` against it.
- Given `daffy-pm`'s definition with `operator.address = "cli"` and a
  local bare repo as `origin`, when a `cli` item says "track: write the M6
  sign-off notes", then in that turn `state.md` gains a `## Work` row with
  the text and a seed id, and a `send` to `operator` names that seed id
  (M6 test 2).
- Given the same agent with no timers and a fake clock, when it runs its
  first turn, then it has one timer with `repeat = "1d"`, reason `nightly
  check`, at 22:00 local. When the clock moves through 7 nights, then each
  night has one `timer` item and one `send` to `operator`, and no other
  `timer_set` (M6 test 3).

The two Replay tests run the definition as their fixtures were recorded,
before M7: without the child fields, with `tools.workdir = "/home/agent"`,
and without rule 8. Recording them again drops that.

Live (`cargo xtask vm-live`):

- **live** `pm-up`: `daffy-pm` runs agentd, and its definition in fleetd
  equals `agents/pm.toml` at the deployed commit, but for `version`.
- **live** `pm-assign`: the replica has an `inbox_received` from the
  operator's DM, then, in the same turn, a `state_changed` that adds a
  `## Work` row and an `ok` reply to the operator ("Identity", after rule
  7) (M6 test 2, after the manual run).
- **live** `pm-nightly`: the replica has 7 `timer` items in a row on 7
  local dates in a row, from a timer that a `set_timer` step of the agent
  made, each at most 15 min after its `fire_at`, each followed by a `send`
  to `operator` in its turn. No `timer_set` or `timer_cancelled` in the
  period has an operator actor (M6 test 3).
- **live** `pm-quiz`, in two parts (M6 test 4, the M2 quiz on a live
  agent):
  - `--only pm-quiz-plant --write`, once on each of days 1-7: sends the
    day's facts (20 in all, fixed in `xtask/src/live/`) to the agent
    through `daffy send` (source `cli`), one message per fact.
  - `--only pm-quiz --write`, on day 30 or later: asks one question per
    fact through `daffy send` and reads the replies. At least 18 of 20
    replies contain the fact's answer.

## Config

The fields in "Definition". No field of its own.

## Not in scope

- `sd` on the VM. The agent reads `.seeds/` as files. Writes to the tracker go through pull requests.
- Building and testing Rust on the VM. CI runs the gates on its branches.
- Acting on other agents of the fleet (human-spec: "potentially"). It
  reads their status and alerts through `fleet.*` (R4 first step); it
  does not read their logs or change their state.
- GitHub Actions status: the `github-mcp` backend has no actions tools.
