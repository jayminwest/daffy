# fleetd/definitions

## Purpose

fleetd stores every version of every agent's definition and is the source
of truth for it. agentd gets each new version and writes it to its
`definition.toml`. fleetd's version always wins.

## Data

### Tables

In fleetd's DB, `/var/lib/fleetd/fleet.db` (`fleetd/supervision.md` owns
the file and its pragmas).

```sql
CREATE TABLE agents (
  name        TEXT PRIMARY KEY,        -- [a-z0-9-]+, also the VM name; a subagent: <parent>/<name> (M7)
  created_at  INTEGER NOT NULL,        -- ms since epoch
  parent      TEXT REFERENCES agents(name)  -- a subagent's parent; NULL for a VM's agent (M7)
);

CREATE TABLE definition_versions (
  agent       TEXT NOT NULL REFERENCES agents(name),
  version     INTEGER NOT NULL,        -- 1, 2, 3, ... per agent, no gaps
  text        TEXT NOT NULL,           -- the full TOML, with `version = <n>`
  sha256      TEXT NOT NULL,           -- of `text`
  saved_at    INTEGER NOT NULL,
  saved_by    TEXT NOT NULL,           -- `operator` (CLI), `dashboard:<email>` (fleetd/auth.md), `revert`, `agent:<parent>` (M7)
  comment     TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (agent, version)
);
```

- Rows are never updated or deleted. A revert is a new version with an
  old text and `saved_by = revert`, whoever reverts; who did it is the
  actor of its `definition_saved` row in `fleet_events`.
- The glossary version of a row is `v<version> (sha256:<first 12 hex>)`
  (`README.md`).

### The `version` field

fleetd sets `version = <n>` in the text on save. It replaces a `version`
line that the input has, and adds one after `name` if the input has none.
No other byte of the input changes. A `version` in the input that is not
the next number is ignored, not an error: the operator does not choose it.

### Save checks

A save is valid if:

1. `definition::parse` from `daffy-core` accepts it: every rule of
   `agentd/definition.md` and `agentd/startup.md`, "Validation", that does
   not need the VM.
2. `name` is the agent's name. A new agent's name is not `run-` and
   digits (`run-7`): that is a procedure run's path
   (`fleetd/procedures.md`, "Model proxy and gateway"), and the roll-ups
   would add the run's rows to the agent's. `def add` refuses it
   `invalid` on `name`. An agent of such a name made before this rule
   stays and runs; nothing renames it.
3. Every hook `cmd[0]` and absolute `cmd` element is a path in
   `/nix/store` (`core/hooks.md`). The VM checks the rest at load.
4. `provider.base_url` is not set, or is fleetd's proxy URL. fleetd's
   model proxy is the only path (O1).
   Every JS plug-in (a hook's `js`, `context.js`) compiles:
   `plugin::check` of `daffy-core` (`core/harness.md`), in fleetd's
   process. The error names the field and the line:
   `<field>: the JS does not compile: <error at line:col>.`
5. The text differs from the latest version. An equal text is not an
   error: the save returns the latest version and adds no row.
6. For a subagent (M7): `subset(parent, child)` of `daffy-core` passes
   against the parent's running definition ("Running version"), and the
   name follows A24 (`agentd/definition.md`, "A child's definition").
   agentd checked both before it sent the save; fleetd checks again, so
   a parent cannot skip the check (A9).

A failed save adds no row. The error lists every `FieldError`, one per
line, in the form of `agentd/definition.md` (O12).

### Child definitions (M7)

A subagent's definition lives in fleetd as an agent's does: versions 1,
2, 3, ... of `<parent>/<name>` in `definition_versions`, and a row in
`agents` with `parent`. A subsession has no definition in fleetd: it
runs on its parent's (`core/children.md`, "Kinds").

```
PUT /v1/children/<name>/definition {text}
200 {version, sha256}                saved, or equal to the latest
422 {error: "invalid", errors: [FieldError, ...]}   a save check failed
```

- The parent's agentd sends it from `spawn_subagent`, before the unit
  starts (`core/children.md`, "Subagent"). fleetd knows the parent from
  `X-Exedev-Source-Vm`: only the VM's agent starts subagents (A3), so an
  `x-daffy-agent` other than the VM's agent gets 403 `wrong_agent`.
- The first save adds the `agents` row `<parent>/<name>`. Each save adds
  a version with `saved_by = agent:<parent>`. A save to a running name
  is a new version; the subagent's sync task loads it.
- The operator can save one too, with `daffy def push <parent>/<name>
  <file>` or the dashboard. The same checks apply.
- A failure adds no row, and the errors name each field with the child's
  value and the parent's (`core/children.md`, "Subset").

### Sync protocol

agentd reaches fleetd through the `fleetd` peer integration
(`agentd/vm.md`). fleetd knows the agent from `X-Exedev-Source-Vm`. No
agent can read another agent's definition. A subagent's agentd asks with
`x-daffy-agent: <parent>/<name>` and gets its own definition; a path
outside the VM's agent gets 403 `wrong_agent`.

```
GET /v1/definition?after=<n>&wait=<seconds>
200  {version, sha256, text}        a version newer than <n> exists
204                                  none after <wait> seconds, or a stop started
404  {error, hint}                   no agent with this VM's name
```

A request with no `X-Exedev-Source-Vm` gets 401.

### The sync task in agentd

From M3, on a VM. One task in agentd, started after `inbox::open()`
(`agentd/startup.md` step 14).

1. `n` = the `version` of the last `definition_loaded`, or 0.
2. `GET /v1/definition?after=<n>&wait=<definition.sync_wait>`. The first
   request after a start asks `after=<n-1>`: a 200 with version `n` is the
   text the file must hold, so the task checks the file as in step 4 at
   once (a hand edit made while agentd was stopped). A 204 to it: the next
   request asks `after=<n>`.
3. On 200: write `text` to `definition.toml` with a temp file in `<data>`,
   `fsync`, `rename`, `fsync` of `<data>`. The file watcher wakes the loop,
   which loads it at the next step boundary (`agentd/loop.md`). The task
   does not append events.
4. Each `definition.check_every`: hash `definition.toml`. If the hash is
   not the `sha256` of the last version fleetd sent, write fleetd's text
   again and raise `definition_overwritten`.
5. fleetd unreachable: retry after `definition.retry`, with no limit. The
   last file stays in use (O10).

A file that a person edits on the VM thus loads at most until the next
check. `definition_loaded` keeps its full text, so the log shows it.

### Commands

On the fleet VM, `daffy` talks to fleetd's control socket
(`fleetd/supervision.md`). Output follows `cli.md`.

| command | does | prints |
|---|---|---|
| `daffy def add <agent> <file>` | adds the agent and its version 1 | `v1 (sha256:…)` |
| `daffy def push <agent> <file> [-m <comment>]` | saves a new version | `v<n> (sha256:…)`, or the errors |
| `daffy def show <agent> [--version <n>]` | prints a version's text | the TOML |
| `daffy def log <agent>` | lists versions | version, time, by, comment, and which one the agent runs |
| `daffy def diff <agent> <a> <b>` | changed field names and a line diff | |
| `daffy def revert <agent> <n> [-m <comment>]` | saves version `n`'s text as a new version | `v<m> (sha256:…)` |

The dashboard (M4) calls the same core functions.

### Running version

The version an agent runs is the `version` of the last
`definition_loaded` in its replica (`agentd/replication.md`). fleetd shows
it next to the latest saved version. It never infers it from the sync
request.

## Functions

In `daffy-core` or `fleetd`, no IO in the core parts.

- `stamp(text, n) -> String`: sets the `version` line. Changes no other
  byte.
- `save(agent, text, by, comment) -> Result<Version, Vec<FieldError>>`:
  the save checks, `stamp`, then one transaction that inserts the row.
- `latest(agent) -> Version`, `get(agent, n) -> Version`,
  `list(agent) -> Vec<VersionMeta>`.
- `wait_after(agent, n, wait) -> Option<Version>`: returns at once if a
  newer version exists, or when one is saved, or `None` after `wait`.

## Invariants

1. Versions of one agent are 1, 2, 3, ... with no gap.
2. A row never changes after its insert.
3. Every stored text passes `definition::parse` of the fleetd binary that
   saved it.
4. Every stored text has `version` equal to its row's `version`.
5. `stamp` changes only the `version` line.
6. A sync response to VM `x` holds only agent `x`'s definition, or that
   of a subagent of `x` that `x-daffy-agent` names.
7. After a save, each agent that can reach fleetd writes the new text to
   its file within `definition.sync_wait`.
8. agentd's file differs from fleetd's latest sent text for at most
   `definition.check_every`, while fleetd is reachable.
9. Every stored version of a subagent passed `subset` against its
   parent's running definition at its save (`core/children.md`,
   invariant 7).

## Failures

| Failure | Behavior |
|---|---|
| Save not valid | No row. The errors list each field, the value and the valid values. |
| fleetd down | agentd keeps its file and its last loaded definition. The sync task retries. |
| fleetd DB lost | Restore of fleetd is `fleetd/supervision.md`. agentd keeps running on its file. A restored fleetd with an older latest version does not roll agents back: the task asks `after=<n>` and gets 204 until a newer version is saved. |
| A field the agent's binary does not know (newer fleetd) | The agent raises `definition_invalid` and keeps its last definition. Ship fields with O13: the agent binary first, then the definition. `daffy def push` and `daffy def revert` warn if any agent of that name runs a binary older than fleetd's: the semver of the `binary` of the last `agentd_started` in its replica is lower than fleetd's. The save still happens. |
| A save that passes fleetd but fails on the VM (a hook path missing there) | `definition_invalid` on the agent. fleetd shows the agent on its old version (see "Running version"). |
| Hand edit of `definition.toml` on the VM | Overwritten within `definition.check_every`. Alert `definition_overwritten`. |
| Two saves at the same time | One transaction each. The second gets the next number. |

### Alerts

| code | raised by | text |
|---|---|---|
| `definition_overwritten` | agentd sync task | `definition.toml did not match fleetd version <version>. agentd wrote fleetd's version again. To change a definition, use daffy def push on the fleet VM.` |

## Tests

- Given a valid definition, when the operator runs `daffy def push`, then
  fleetd stores version `n+1`, and its text has `version = n+1`.
- Given a text with `version = 99`, when it is saved as version 3, then
  the stored text has `version = 3`, and every other byte equals the input.
- Given a definition with `tools.enabeld`, when it is pushed, then the
  command exits with 5, prints the field and `tools.enabled`, and no row is
  added.
- Given a hook path outside `/nix/store`, then the save fails and names the
  path.
- Given a save of version 4, then agentd's file has version 4 within
  `definition.sync_wait`, and the log has `definition_loaded` with
  `v4 (sha256:…)` (M4 test 2, with the CLI in place of the dashboard).
- Given a save of the same text as the latest, then no row is added.
- Given agent `a`'s VM, when it requests a definition with a forged
  `X-Exedev-Source-Vm: b`, then the response is `a`'s definition. (The edge
  sets the header: `vm-live`.)
- Given fleetd down, when the operator saves a version and fleetd starts
  again, then agentd gets it within `definition.sync_wait`.
- Given a hand edit of `definition.toml`, then within
  `definition.check_every` the file has fleetd's text again, and the log
  has `definition_overwritten`.
- Given a hand edit of `definition.toml` while agentd is stopped, and no
  newer version in fleetd, when agentd starts, then the file has fleetd's
  text again, and the log has `definition_overwritten`.
- Given `daffy def revert a 2` when the latest is 5, then version 6 has
  version 2's text with `version = 6`.
- Given a model change in a new version, then the agent compacts with the
  old model before the next call (R17, `core/compaction.md`).
- Given a child definition with a tool or a `limits.daily_cost` beyond
  its parent's, sent straight to `PUT /v1/children/<name>/definition`,
  then fleetd answers 422 with each field, the child's value and the
  parent's, and adds no row (M7 done-when 5).
- Given a child named `sub-1` or `Lead`, then the save fails and names
  `name`.
- Given a subagent `pm/lead`, then its sync request gets `pm/lead`'s
  definition, and a request from VM `qa` with `x-daffy-agent: pm/lead`
  gets 403 `wrong_agent`.

## Config

| field | default | meaning |
|---|---|---|
| `definition.sync_wait` | `60s` | long-poll time of one sync request |
| `definition.retry` | `10s` | wait after a failed sync request |
| `definition.check_every` | `60s` | how often the sync task hashes the file |

## Not in scope

- Which version the model proxy accepts during a model switch:
  `fleetd/model-proxy.md`.
- Making the agent's VM and its first `agentd init`: `agentd/vm.md`, "New
  VM".
- The dashboard editor: `fleetd/dashboard.md` (M4).
- Removing an agent: post-MVP.
