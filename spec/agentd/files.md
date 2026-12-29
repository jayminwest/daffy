# agentd/files

## Purpose

Tracks the files that the agent has seen in its current context, and
`state.md`. The log records where each view came from. A change from
outside the agent's steps goes to the model as a `system` item. A `write`
or `edit` on a stale view fails with the fix. This is the one file tracker
in agentd.

## Data

### File view

A view is one sight of a file's content by the model: a `read`, a `write`
or an `edit`. The step output holds it, next to the text that the model
sees.

```rust
struct FileView {
    path: PathBuf,            // absolute, symlinks resolved
    hash: Hash,               // sha256 of the bytes after the step; over
                              // files.max_hash_bytes: size:<n>:mtime:<ns>
    size: u64,
    mtime: Timestamp,         // ns precision
    git: Option<GitInfo>,     // if the file is in a git work tree
}

struct GitInfo {
    commit: String,           // HEAD commit of the work tree
    dirty: bool,              // the file differs from HEAD
}
```

`path` is the same path `daffy files` answers with for the same file: a
tool's `~` is the tool user's home (`core/tools.md`, "Paths"), and
`daffy files` runs as that user (`fleetd/dashboard.md`, "Files"), so a
view and the page's `current`/`stale` mark are about one path.

The log keeps every view forever. That is the provenance that human-spec
asks for. The content follows the blob rules (`core/log.md`).

### What the model sees

A `read` output starts with one line:

```
<path> · modified 2026-10-25 13:02 -07:00 (2h ago) · git 3f9c2e1 (dirty)
```

- Times use the definition's `timezone`. The relative time is relative to
  the `ts` of the step's `step_completed` (`core/context.md`, "Time format").
- The git part is left out if the file is not in a work tree.

### Tracked files

The tracked set is `state.path`, and every path with a view at or after
the head. The set is small: the context holds at most the tail.

`state.path` is always tracked, with or without a view. A change to it is
a `state_changed` event with the full text (`core/state.md`), not a
`file_changed` event. Every other rule in this file applies to it.

Only regular files are tracked and hashed. A file over
`files.max_hash_bytes` is tracked by `size` and `mtime` only, with `hash`
set to `size:<n>:mtime:<ns>`.

```sql
CREATE TABLE files (
  path       TEXT    PRIMARY KEY,
  hash       TEXT,                           -- NULL if the file is gone
  size       INTEGER,
  mtime      INTEGER,                        -- unix ns
  view_seq   INTEGER REFERENCES events(seq),  -- the last view; NULL for state.path with no view
  change_seq INTEGER REFERENCES events(seq)  -- the last file_changed, if later
);
```

### Change event

```rust
enum ChangeCause { Step, External }

struct FileChanged {          // event kind: file_changed
    path: PathBuf,
    old_hash: Option<Hash>,   // None if the file was gone
    new_hash: Option<Hash>,   // None if the file is gone
    size: Option<u64>,        // None if the file is gone
    mtime: Option<Timestamp>, // None if the file is gone
    cause: ChangeCause,
}
```

- `Step`: a tool step changed a tracked file without a view, for example
  `bash` with `sed`. `step_id` is set. No `system` item: the model ran the
  step.
- `External`: the file changed outside every step: the operator, `git
  pull` in a terminal, a change while agentd was down. agentd also receives
  a `system` item (`core/inbox.md`).

## Functions

These functions are the `Files` trait in the core crate (`core/tools.md`,
`StepCtx`). `observe` and `check` run in the writer task
(`agentd/loop.md`), so a tracked-set read never races a write.

- `view(path, step_id) -> FileView`: called by `read`, `write` and `edit`
  after the effect. Hashes the file, gets the git info, and returns the view
  for the step output.
- `observe(step_id)`: called after each tool step, before `step_completed`
  commits. For each tracked file whose `mtime` or
  `size` changed since the `files` row: hash it. A new hash with no view in
  this step → `file_changed{cause: Step}` in the same transaction. For
  `state.path`, any new hash → `state_changed{cause: Step}`, with or
  without a view.
- `check()`: called by startup (`agentd/startup.md`, "Files") and by the
  loop at each step boundary before `next()`. The same test as `observe`.
  A new hash → `file_changed{cause: External}` (or `state_changed`) and one
  `system` item that lists every changed path, in one transaction. At
  startup, a missing `state.md` → `state::restore()`.
- `guard(path) -> Result<(), String>`: called by `write` and `edit` before
  the effect, unless `files.require_view` is `off`. The two refusals are
  two rules, and the setting says which run:
  - **Stale** (every setting but `off`): the file changed on disk since
    the model's last view. A fact the model cannot know, so every setting
    but `off` keeps it.
  - **Never read** (`always` only): the model has no view of the file at
    or after the head. A guard against a blind edit; `stale` leaves it to
    the model, for a whole-content `write` of a file it never read.
  - The file does not exist → `Ok`. A new file needs no view.
  - `write` only: the current hash equals the hash of `content` → `Ok`. A
    rerun of a `write` after a crash thus passes.
  - The path has no view at or after the head, under `always` → `Error`:
    `you have not read <path> in this context. Read it, then try again.`
  - The current hash differs from the hash of the last view → `Error`:
    `<path> changed since you last read it at <time> (<by>). Read it again,
    then try again.` `<by>` is `by step <step_id> (<tool>)` or `outside
    your steps`.
  - Else `Ok`.

## Invariants

1. Every `read`, `write` and `edit` step that touches a file has a
   `FileView` in its output.
2. A `write` or `edit` on an existing file runs only if the model's last
   view of it is current (under `files.require_view = always` and
   `stale`), and only if the model has a view of it at all (under
   `always`).
3. Every change to a tracked file is a `file_changed` or `state_changed`
   event, or a view.
4. A `file_changed{cause: External}` and its `system` item commit in one
   transaction.
5. The `files` table equals a rebuild from the log. The rebuild reads each
   `FileView` from the step outputs at or after the head, and each
   `file_changed` and `state_changed` after it.
6. `state.path` is always in the tracked set.
7. `check` and `observe` never open a file that is not a regular file.

## Failures

| Failure | Behavior |
|---|---|
| A change keeps the same `mtime` and `size` | Not detected until the next view. The `guard` still hashes, so a stale `write` or `edit` still fails. Accepted. |
| Two parallel steps, one changes a tracked file | `observe` of the first step to complete gets the change. Accepted, as in `core/state.md`. |
| Tracked file deleted | `file_changed` with `new_hash: None`. A later `edit` fails because the file does not exist. |
| `git` metadata not readable | `git: None`. Not an error. |
| A large tracked set | Each check is one `stat` per path. A hash runs only on a changed `mtime` or `size`. |
| A tracked path becomes a FIFO, socket or device | Treated as gone: `file_changed` with `new_hash: None`. agentd never opens it. |
| A tracked file over `files.max_hash_bytes` | Tracked by size and mtime. `guard` compares the same way. |

## Tests

- Given a `read` of a file in a git work tree, then the step output has the
  path, hash, size, `mtime` and HEAD commit, and the model sees the
  header line.
- Given an `edit` on a file with no view since the head, then the outcome
  is `Error` with `you have not read <path>`, and the file does not change.
- Given a `read`, then a `bash` step that runs `sed` on the file, when the
  model calls `edit`, then the outcome is `Error` with `by step <id>
  (bash)`, and the log has `file_changed{cause: Step}`.
- Given a `read`, then an external change while agentd runs, then at the
  next step boundary the log has `file_changed{cause: External}` and one
  `system` item.
- Given a tracked file changed while agentd is down, when agentd starts,
  then the log has `file_changed{cause: External}` before
  `agentd_started`.
- Given a `write` that creates a new file, then no view is needed.
- Given a kill after a `write` changes an existing file and before
  `step_completed`, when recovery reruns the step, then the guard passes,
  and the step completes `Ok`.
- Given `files.require_view = "off"` (`false`), then `edit` with no view
  runs.
- Given `files.require_view = "stale"`, then an `edit` of a file the model
  never read runs, and one of a file that changed since its `read` is
  `Error` with `changed since you last read it at`, which a `read` then
  clears.
- Given a compaction, then files with views only before the new head leave
  the tracked set.
- Given 3 files changed outside the steps at one boundary, then one
  `system` item lists all 3.
- Given a tracked path replaced by a FIFO, then `check` does not block, and
  the log has `file_changed` with `new_hash` not set.
- Given `state.md` with no view, when a `bash` step changes it, then the
  log has `state_changed{cause: Step}` with the text.

## Config

| field | default | meaning |
|---|---|---|
| `files.require_view` | `always` | which refusals `write` and `edit` get: `always` (`true`) both, `stale` only the changed file, `off` (`false`) neither |
| `files.git` | true | add `GitInfo` to views |
| `files.max_hash_bytes` | `100MB` | larger files are tracked by size and mtime only |

## Not in scope

- Versions, archive and search of `state.md`: `core/state.md`.
- File browsing from the dashboard (M4) and a terminal (post-MVP). A
  terminal change is an `External` change.
- Files that the model never viewed. agentd does not watch the disk.
