# core/state

## Purpose

`state.md` is the agent's medium-term understanding of the world. The agent
edits it like any other file. The log keeps every version. The `archive`
holds items that compaction moves out of `state.md`, and `search` finds them
again.

## Data

### state.md

A Markdown file on the agent's VM at `state.path`. The agent changes it with
normal tools (`write`, `edit`, `bash`). agentd does not parse it.

Every change of the file's content is a `state_changed` event, so the
projection can be rebuilt from the log. The file tracker in
`agentd/files.md` writes these events: `state.md` is a tracked file that is
always in the tracked set, and its change event holds the full text.

```rust
struct StateChanged {        // event kind: state_changed
    hash: Hash,              // sha256 of the content
    text: Option<String>,    // the full content; None if an earlier state_changed has this hash
    cause: ChangeCause,      // agentd/files.md: Step or External
}
```

The text of a version is the `text` of the first `state_changed` with its
hash. A return to an earlier content thus stores no second copy.

```sql
CREATE TABLE state_versions (
  version_seq  INTEGER PRIMARY KEY REFERENCES events(seq),  -- the state_changed event
  step_id      INTEGER REFERENCES events(seq),              -- NULL if cause = external
  hash         TEXT    NOT NULL,
  size         INTEGER NOT NULL,
  cause        TEXT    NOT NULL CHECK (cause IN ('step','external'))
);
```

The text lives in the event, not in the projection. The log keeps every
version forever. That is the record of state that human-spec asks for.

### archive

Items that compaction moves out of
`state.md`. Each item is one `archive_added` event.

```rust
struct ArchiveAdded {         // event kind: archive_added
    text: String,
    about: Option<Timestamp>, // when the fact was true or happened; set by the agent
    from_version: Seq,        // the state_versions row the item came from
}
```

```sql
CREATE TABLE archive (
  item_seq    INTEGER PRIMARY KEY REFERENCES events(seq),  -- the archive_added event
  about       INTEGER,                                     -- unix ms, UTC
  added_at    INTEGER NOT NULL                             -- the event ts
);
```

Only compaction adds to the archive, from the fork's `<archive>` blocks
(`core/compaction.md`). There is no archive tool. The archive is
append-only in the MVP. An item that is no longer true stays. A newer item
can say that it replaces an older one.

### search

One tool for recall over the log and the archive.

```rust
struct SearchQuery {
    text: String,
    since: Option<Timestamp>,
    until: Option<Timestamp>,
    sources: Vec<SourceFamily>,  // empty = all
    include_generated: bool,     // default false (R16)
    limit: u32,                  // default limits.search_results
}

enum Label { Event, Archive, State, Generated }

struct SearchHit {
    seq: Seq,
    ts: Timestamp,               // the original time
    label: Label,
    source: Source,
    excerpt: String,
}
```

- Index: SQLite FTS5 with BM25 over archive text, `state_changed` text, inbox
  bodies, model output text and tool output in events. Not blob content
  (`core/log.md`).
- `Generated`: handoffs and every event that a compaction fork wrote. Left
  out by default. Labeled when included (R16).
- `State` hits are deduped. Many versions of `state.md` hold the same
  passage, so a match returns only the newest version that has it, with
  `also in <n> earlier versions, first at <time>`.
- Each hit renders with its absolute time and its time relative to the
  `ts` of the search step.


## Functions

- `text(version) -> String`: the text of a `state_versions` row.
  Compaction uses it for the snapshot in the prefix.
- `restore()`: called by `files::check` at startup if `state.md` is
  missing. Writes the last version's text to the file. Appends nothing.
  It checks and writes the file as the tool user (`agentd/vm.md`).
- `init()`: called by `agentd init`. If `state.md` exists, its content is
  the first version. Else agentd writes an empty file. Either way, append
  `state_changed{cause: External}` with no `system` item. It reads or
  makes the file as the tool user (`agentd/vm.md`).
- `search(query) -> Vec<SearchHit>`: the `search` tool.

## Invariants

1. Every content of `state.md` that a model call could see is a
   `state_changed` event.
2. A `state_changed{cause: Step}` event commits in the same transaction as
   the `step_completed` of its step.
3. After startup step "Files" (`agentd/startup.md`), the file's hash
   equals the last version's hash.
4. `archive_added` events come only from compaction.
5. Every search hit carries its original `ts`.
6. `search` with `include_generated = false` returns no `Generated` hit.

## Failures

| Failure | Behavior |
|---|---|
| Crash after a step changes the file, before `step_completed` | The step is in flight. Recovery applies its policy. Then `files::check` records any remaining difference as `External`, with a `system` item. |
| Operator edits `state.md` while agentd runs | `files::check` at the next step boundary records it as `External`, with a `system` item. A change during a running tool step goes to that step. Accepted. |
| `state.md` over `limits.state_bytes` | Not an error. The next compaction's fork must make it smaller (`core/compaction.md`). |
| File deleted | `restore()` at startup. During a run, the next check records an empty version. |

## Tests

- Given a `write` to `state.md`, then the same transaction has
  `step_completed` and `state_changed{cause: Step}` with the new text.
- Given a `bash` step that runs `sed` on `state.md`, then a `state_changed`
  event records the change.
- Given a kill after the file write and before `step_completed`, when agentd
  restarts, then after startup the file hash equals the last
  `state_changed` hash.
- Given an edit to `state.md` from a terminal while agentd is idle, then at
  the next step boundary the log has `state_changed{cause: External}` and
  a `system` item.
- Given a step that restores an earlier content of `state.md`, then its
  `state_changed` has no `text`, and `text(version)` returns the content.
- Given an edit to `state.md` while agentd is down, when agentd starts, then
  the log has `state_changed{cause: External}` and a `system` item.
- Given a deleted `state.md`, when agentd starts, then the file holds the
  last version's text.
- Given an archive item and a handoff that both match a query, then `search`
  returns the archive item with label `Archive`, and not the handoff.
- Given a passage that is in 40 versions of `state.md`, then `search`
  returns one `State` hit: the newest version, with `also in 39 earlier
  versions` and the time of the first.
- Given `include_generated = true`, then the handoff returns with label
  `Generated`.
- Given 1000 state versions, when the projection is rebuilt, then
  `state_versions` is identical.

## Config

| field | default | meaning |
|---|---|---|
| `state.path` | `~/state.md` | path of the state file |
| `limits.state_bytes` | `24KB` | the size that a compaction fork must reach |
| `limits.search_results` | 10 | default hits per search |

## Not in scope

- When and how compaction edits state and adds to the archive: `core/compaction.md`.
- Where the snapshot sits in the request: `core/context.md`.
- Shared memory across agents.
- Retrieval without a tool call (breadcrumbs). human-spec rules it out for
  the MVP.
