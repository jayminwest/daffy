# agentd/startup

## Purpose

Takes agentd from process start to the first `loop::next()`. Every start is
a recovery: a deploy, a crash and a reboot all take the same path. No
delivery happens until recovery is complete (R14).

## Data

### Command line

```
agentd --data <dir> [--tool-user <user>] [--operator <user>] [--fleetd <url>] [--parent <agent>]   run the agent (a subagent with --parent)
agentd init --data <dir> [--tool-user <user>]                                   make a new agent
agentd bg-start --data <dir> --tool-user <user> <step_id>                       start a background job's unit (root, only from daffy-bg-start@.service; agentd/vm.md)
agentd --version                                     agentd <semver> (<sha12>)
```

- `--data`: the agent's data directory. Required, no default: without it
  agentd exits with 2 (`no data directory`, hint `run agentd --data
  <dir>`). This value is an argument, not a definition field, because
  agentd needs it before it can read a definition. (`daffy`, the CLI,
  has a default: `agentd/vm.md`.)
- `--tool-user`: every tool effect runs as this user (`agentd/vm.md`,
  "How a tool runs as `agent`"). Linux only. A user that does not exist,
  is root or is agentd's own user, or any use off Linux, exits with 2.
  With it, a `tools.workdir` or a `state.path` directory that the user
  cannot write is not valid.
- `--operator`: the only user the control socket answers
  (`agentd/channels/cli.md`): `exedev` on a VM. Default: agentd's own
  user. A user that does not exist exits with 2.
- `--version`: the semver and the 12-hex commit of the build, the same
  text as `agentd_started.binary`. A build with no commit known (no git,
  no `DAFFY_COMMIT`) says `unknown`.
- `--fleetd`: fleetd's URL through the `fleetd` integration, with no
  path: `https://fleetd.int.exe.xyz` (agentd adds `/v1/...`). The NixOS
  module passes `daffy.fleetdUrl` (`agentd/vm.md`). With it, agentd syncs its definition
  from fleetd (`fleetd/definitions.md`, "The sync task in agentd").
  Without it, agentd only reads its file, and a definition with `slack`
  in `channels.enabled` exits with 2 at step 8: Slack messages come in
  only through fleetd (`agentd/channels/slack.md`).
- `--parent`: the VM's agent, when `<dir>` is a subagent's
  (`<data>/children/<name>`, `core/children.md`, "Subagent"). A log whose
  `agent.parent` is another agent, or none, exits with 2 and names the
  flag to use. `daffy-child@.service` passes it (`agentd/vm.md`).

`agentd init` is the only way to make an agent. It:

1. Fails with exit 4 (`conflict`) if `<data>/agent.db` exists.
2. Reads and validates `<data>/definition.toml`. Not valid → exit 5.
3. Creates `agent.db.new` (first removing one a kill left), the schema,
   and the `agent` row with `name` from the definition and epoch 1
   (`core/log.md`).
4. Appends `definition_loaded`, then `state::init()`, then
   `compaction::run_direct(Init)`, which stores the first prefix. Then it
   checkpoints `agent.db.new` into one file, renames it to `agent.db` and
   syncs `<data>`: a kill at any point leaves no `agent.db` or a whole
   one. A subagent's spawn and `agentd subsession` make their logs the
   same way (`core/children.md`, "Subagent", "Lost").
5. Prints the data directory and the command to start agentd.

`agentd` with no `agent.db` exits with 3 (`not_found`). It never makes a
new agent: a deleted DB must not turn into a blank agent with the same
name.

### Data directory

| path | holds |
|---|---|
| `<data>/definition.toml` | the definition (see below) |
| `<data>/agent.db` | the log and its projections (`core/log.md`) |
| `<data>/agentd.sock` | the control socket (`agentd/channels/cli.md`) |
| `<data>/agentd.lock` | the lock (see below) |
| `<data>/bg/<step_id>/` | output and exit code of a background job (M3); with a tool user, its job file, and the output is in `/var/lib/daffy-bg/<step_id>/` (`agentd/vm.md`) |
| `<data>/outputs/` | full text of tool outputs and item bodies over the caps (`core/log.md`, "Blobs") |
| `<data>/sub/<step_id>/` | a subsession's data directory (M7, `core/children.md`, "Subsession") |
| `<data>/children/<name>/` | a subagent's data directory (M7, `core/children.md`, "Subagent") |

### SQLite settings

Set on every open:

| pragma | value | why |
|---|---|---|
| `journal_mode` | `WAL` | readers do not block the writer |
| `synchronous` | `FULL` | a committed event survives a power loss. `step_started` must exist before its effect. |
| `foreign_keys` | `ON` | `step_id` refers to a real event |
| `busy_timeout` | `5000` | readers such as the replica stream wait, not fail |
| `wal_autocheckpoint` | `1000` | pages; the SQLite default, set so that it is explicit |

### Definition source

agentd reads the definition only from `<data>/definition.toml`, in every
milestone. Its version is in the glossary (`README.md`). The schema is
`agentd/definition.md`.

- M0-M2: the operator edits the file.
- From M3: an agentd task gets each new version from fleetd and writes it
  to the file with a temp file and a rename (`fleetd/definitions.md`). The
  file also holds fleetd's version number, as the field `version`.

The loop and startup see only the file. M3 adds a writer of the file, not a
second path.

`definition_loaded` holds the full definition text and its version. agentd
appends it only when the version differs from the last one in the log. The
last `definition_loaded` is thus the last valid definition, and it survives
a restart.

agentd watches the file. A change wakes the loop, and the loop
loads it at the next step boundary (`agentd/loop.md`, `next()` step 1).

### Validation

A definition is valid if:

- every required field is set (`agentd/definition.md`);
- `name` equals the name in the `agent` table;
- every tool in `tools.enabled` exists in this binary (`core/tools.md`);
- every hook path exists, and the agent cannot write it (`core/hooks.md`);
- every channel in `channels.enabled` exists in this binary
  (`core/channels.md`);
- every field name is known, and every value has the correct type and
  unit.

A field of a later milestone is known from M0. Validation checks it, and
agentd ignores it until its milestone. A definition thus stays valid
across binary versions.

An error lists every problem, with the field, the value, and the valid
values if they are known (O12). An unknown field is an error, not a
warning: a typo must not fall back to a default.

### Exit codes

Codes 0-5 follow the CLI contract (`cli.md`). Codes 6 and 7 are
agentd's own, because fleetd must tell them apart.

| code | name | meaning | operator action |
|---|---|---|---|
| 0 | ok | clean stop (SIGTERM) | none |
| 1 | error | an error with no other code | read stderr |
| 2 | usage | bad arguments | read the hint |
| 3 | not_found | no `agent.db` in the data directory | run `agentd init --data <dir>`, or restore the DB |
| 4 | conflict | the lock is held: another agentd runs on this data directory. `init`: the DB exists. | stop the other agentd |
| 5 | invalid | `init` only: the definition is not valid. A start always has a logged definition. | fix the definition |
| 6 | log_too_new | the DB's schema is newer than the binary (step 2), or `check_versions` failed: the log is newer than the binary | deploy a newer binary |
| 7 | db_corrupt | `check_integrity` failed | restore (`agentd/replication.md`, M3) |

A start that exits with 2-7 writes nothing to the log. Before every exit
other than 0, agentd writes a full error to stderr (see `README.md`,
"Errors"). From M3, fleetd reads the exit code and the last stderr lines
(`fleetd/supervision.md`).

## Functions

### `start()`

In this order. A failed step exits with its code.

0. **Key.** Read `OPENROUTER_API_KEY` (M0-M2) and remove it from the
   process environment (`core/provider.md`, "Key").
1. **Lock.** Take an exclusive `flock` on `<data>/agentd.lock`. Held → exit
   4. The lock lasts for the life of the process.
2. **Open.** Open `agent.db`, set the pragmas, and refuse a DB from a newer
   binary. No file → exit 3. `user_version` past this binary's → exit 6
   (`core/log.md`, "Schema rollout").
3. **Integrity.** `log::check_integrity()`, with the blob check. Fail →
   exit 7.
4. **Versions.** `log::check_versions()`. Fail → exit 6.
5. **Migrate.** Apply additive migrations (`core/log.md` invariant 7).
6. **Projections.** If the projection schema version changed:
   `log::rebuild_projections()`.
7. **Definition.** Read the definition source and validate it.
   - Valid → use it from step 13 on. It is logged in step 13.
   - Not valid → use the last logged definition, and raise
     `definition_invalid` in step 13 with the validation errors.
8. **Control socket.** Start the `cli` channel (`agentd/channels/cli.md`).
   From here, `daffy send`, `pause`, `status` and `follow` work. Items
   arrive and wait (R14).
9. **Recover.** `step::recover()` with the last logged definition. Every
   in-flight step completes by its stored policy (`core/step.md`). This
   includes fork steps.
10. **Files.** `files::check()` (`agentd/files.md`). This also checks
    `state.md`, and restores it if it is missing.
11. **Background jobs and children.** Check each started job with no
    result (`core/step.md`, "Backgrounded tools"). M3. Then, on a host
    with units (M7, `core/children.md`):
    - **Subagents (A4).** Each subagent with `subagent_started` and no
      `subagent_ended` whose unit `daffy-child@<name>.service` does not
      run is started again: a kill or a reboot, or a spawn whose step
      ended before its unit started, brings it back. Its own agentd then
      runs this same startup. A failed start is a line on stderr;
      startup goes on.
    - **Subsessions (A5).** One poll of the subsession watcher: each
      `subsession_started` with no item, whose unit no longer runs, gets
      its one `subsession:<step_id>` item through `receive` (the inbox
      is still closed, so it waits). Its status is `done` or `failed`
      from the result the subsession wrote, `ended` after `end_child`,
      else `lost`, naming its last committed step. A subsession is never
      started again. A unit that still runs is frozen or thawed, and
      each subagent paused or resumed by `Parent`, as the agent is
      paused or not (A13).
    - Then the watcher thread polls every second, and removes the data
      directories that `core/children.md`, "Log after the end", allows.
12. **Down time.** `down = now - ts of the last event before this start`.
13. **Started.** In one transaction: `definition_loaded` if the version
    changed, any `alert_raised`, `agentd_started`, and their `system`
    items (`core/inbox.md`).
14. **Open the inbox.** `inbox::open()`, then `inbox::fire_due(now)`.
15. **Channels.** `channels::start_all()`: every other channel. Then,
    for an agent with `--fleetd` (not a subagent or a subsession), the
    inbound task of fleetd's queue whatever `channels.enabled` says
    (`fleetd/chat.md`, "Inbound queue"; `agentd/channels/web.md`, "Inbound").
16. **Hook.** Run the `on_start` notify hooks.
17. **Loop.** A step boundary, then `loop::next()`. An unfinished
    compaction continues there (`agentd/loop.md`, step 3).

### Stop during startup

agentd listens for SIGTERM and SIGINT before step 1. A signal that comes
during startup does not end the process and does not abort startup:
startup completes every step, then the first step boundary of the loop
sees the stop (`agentd/loop.md`, "Stop"). The loop starts no step and
delivers no item. The log thus ends with `agentd_started`, then
`agentd_stopping`, and agentd exits with 0. A step that recovery
completes is the same step that the next start would complete.

### `AgentdStarted`

```rust
struct AgentdStarted {        // event kind: agentd_started
    binary: String,           // version and git commit
    definition: String,       // definition version
    down_ms: u64,             // step 12
    in_flight: u32,           // steps that recover() completed
    poisoned: u32,            // steps that recover() poisoned
}
```

## Invariants

1. At most one agentd holds the lock for a data directory.
2. No event is appended before steps 3 and 4 pass. Before step 9, only
   the control socket appends events: items and pauses.
3. `agentd_started` commits after `recover()` returns, and before
   `inbox::open()` (R14).
4. No `inbox_delivered` and no new step happen before `inbox::open()`.
5. Every start, for any reason, runs the same steps in the same order.
6. agentd runs only with a definition that passed validation.
7. A paused agent is still paused after a start. Recovery still runs: it
   only completes steps that were in flight, and each policy is safe by
   definition.

## Failures

| Failure | Behavior |
|---|---|
| Crash during startup, before `agentd_started` | The next start runs every step again. Each step is safe to repeat: recovery and the file check read the log. |
| Crash loop: agentd crashes in the same step at each start | `limits.poison` stops a step that crashes agentd. A crash outside a step is visible as many starts with no `agentd_started`. From M3, fleetd alerts on it (`fleetd/supervision.md`). |
| Definition file deleted while agentd runs | Same as a file that is not valid: keep the last definition and raise `definition_invalid`. |
| `agent.db` deleted | The next start exits with 3. The hint names `agentd init` and the restore (M3). |
| Disk full at startup | The first append fails. agentd exits with code 1. It does not crash-loop faster than the service manager's backoff (`agentd/vm.md`). |
| Wall clock earlier than the last event's `ts` | `down_ms` is 0. The event keeps the real `ts`. Order is by `seq` (`core/log.md` invariant 3). |

## Tests

- Given a running agentd, when a second agentd starts on the same data
  directory, then it exits with code 4, and the log does not change.
- Given `OPENROUTER_API_KEY` set, then the environment of every tool and
  hook lacks it.
- Given a log with a `(kind, v)` the binary does not know, then agentd
  exits with code 6 and appends nothing.
- Given a corrupt DB, then agentd exits with code 7.
- Given a definition with an unknown field `tools.enabeld`, then the error
  names the field and the valid field names, and `agentd init` exits with
  code 5.
- Given no `agent.db`, when agentd starts, then it exits with code 3, and
  stderr names `agentd init`.
- Given an existing `agent.db`, when `agentd init` runs, then it exits with
  code 4, and the DB does not change.
- Given `agentd init`, then the log has `definition_loaded`,
  `state_changed`, `compaction_started` and `compaction_completed`, in
  that order.
- Given a first start, then the log has `agentd_started` and no restart
  `system` item.
- Given a long rerun in recovery, when `daffy status` runs, then it
  answers.
- Given a definition with `name = "b"` and an `agent` row with name `a`,
  then the definition is not valid.
- Given a definition that is not valid and an earlier logged definition,
  then agentd starts with the logged one, and an alert names the errors.
- Given an exit with code 2, 3, 4, 5, 6 or 7, then stderr names the failed
  check, the values that failed it, and the operator action from the table.
- Given an in-flight step and an item that arrives during startup, then the
  log has the step's `step_completed`, then `agentd_started`, then any
  `inbox_delivered`.
- Given agentd down for 2 h, then `agentd_started` has `down_ms` of about
  2 h, and the `system` item says so.
- Given the same definition file at two starts, then the log has one
  `definition_loaded`.
- Given a kill at each startup step in turn, when agentd starts again, then
  it reaches the loop, and the log has one `agentd_started` for that start.
- Given SIGTERM while step 9 reruns a step, then the step completes,
  agentd exits with 0, the log ends with `agentd_started` and then
  `agentd_stopping`, and no step or delivery comes between them.
- Given a paused agent, when agentd restarts, then it is still paused, and
  no in-flight step remains.
- Given a projection schema change, then startup rebuilds the projections,
  and they equal a rebuild from the log.
- Given a subsession that ends while its parent's agentd is down, when
  agentd starts, then its item is in the inbox after step 11, once, and
  no second unit starts.
- Given a subsession whose unit died with no result, then it gets one
  `lost` item.
- Given a running subagent with no unit, when agentd starts, then step 11
  starts its unit.

## Config

None. `--data` is an argument. Every limit that startup
uses lives in the file that owns it.

## Not in scope

- The service manager, restart policy and NixOS unit: `agentd/vm.md`.
- File checks: `agentd/files.md`.
- Restore of a corrupt DB and the epoch check (R12):
  `agentd/replication.md`.
- Definition storage and versions in fleetd: `fleetd/definitions.md`.
