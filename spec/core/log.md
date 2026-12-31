# core/log

## Purpose

The append-only record of everything that happens to one agent. The source of
truth for execution, recovery, context and the dashboard.

## Data

One SQLite DB per agent, on the agent's VM. Owned by agentd.

```sql
CREATE TABLE events (
  seq        INTEGER PRIMARY KEY AUTOINCREMENT,  -- order; never reused
  ts         INTEGER NOT NULL,                   -- unix ms, UTC, wall clock at append
  kind       TEXT    NOT NULL,                   -- see "Event kinds"
  v          INTEGER NOT NULL,                   -- payload schema version for this kind
  source     TEXT    NOT NULL,                   -- see glossary: source
  step_id    INTEGER REFERENCES events(seq),     -- NULL if not part of a step
  payload    TEXT    NOT NULL                    -- JSON, schema = (kind, v)
);

CREATE TABLE agent (                             -- one row, written by `agentd init`
  name       TEXT    NOT NULL,                   -- a child's: its path (core/children.md)
  epoch      INTEGER NOT NULL,                   -- 1 at init; +1 per restore (R12)
  created_at INTEGER NOT NULL,                   -- unix ms
  parent     TEXT                                -- the parent's path; NULL for a VM's agent (M7)
);
```

A child (M7) has its own DB in its own data directory
(`core/children.md`, "Kinds"). Its `agent` row's `name` is its path, the
value of `x-daffy-agent`: `<agent>/<name>` for a subagent,
`<agent>/sub-<step_id>` or `<agent>/<name>/sub-<step_id>` for a
subsession. `parent` is the path of its parent. `parent` comes with a log
migration (`ALTER TABLE agent ADD COLUMN parent TEXT`): a log from before
M7 reads as a VM's agent.

```rust
struct Event {
    seq: Seq,
    ts: Timestamp,
    kind: EventKind,      // typed payload; (kind, v) decoded and upcast on read
    source: Source,
    step_id: Option<Seq>,
}
```

Column defaults: `source` is `agentd` for an event that agentd writes for
itself. `step_id` is set on every event that a step writes, and on the
`step_started` that opens the step (`step_id = seq`).

Search index: an SQLite FTS5 table with BM25 over a text projection of
each payload. Each kind defines which of its fields go in the index. The
`search` tool is in `core/state.md`. The index exists from M0, so that a
later milestone does not need a rebuild.

### Wire encoding

Every payload follows these rules. They are part of the `(kind, v)` schema.

| value | encoding |
|---|---|
| enum | `snake_case` string, for example `"surface"`, `"end_turn"` |
| enum with data | `{"type": "<snake_case>", ...fields}` |
| timestamp | integer, unix ms, UTC |
| duration | integer, ms |
| hash | `sha256:` and 64 lowercase hex characters |
| file hash | a hash, or `size:<bytes>:mtime:<unix ns>` for a file over `files.max_hash_bytes` (`agentd/files.md`) |
| file mtime | integer, unix ns (change detection needs ns precision) |
| optional field | left out when `None`. Never `null`. |
| `v` | starts at 1 for every kind |

### Blobs

Large tool output lives in a `blobs` table, not in the event. A blob exists
only while an event in the tail refers to it. The log keeps the provenance
forever. The content is kept only while the model can see it.

```sql
CREATE TABLE blobs (
  hash   TEXT    PRIMARY KEY,   -- see "Wire encoding"
  size   INTEGER NOT NULL,
  bytes  BLOB    NOT NULL
);
```

Rules:

1. **Cap before the model sees it.** A tool result over
   `limits.tool_output_lines` or `limits.tool_output_bytes` is cut at the
   first cap it passes. agentd writes the full output to
   `<data>/outputs/<step_id>.txt`. The result ends with the cut marker:
   `[cut: showed <a> of <b> <lines|bytes>. Full output: <path>]`. A cut
   `bash` result then repeats its last line (`exit <code>` or
   `timed out after <t>`) after the marker, so the model sees the status.
2. **Store what the model saw.** The stored output is the capped output,
   byte for byte.
3. **Threshold.** Output over `limits.blob_threshold` goes in `blobs`. The
   event payload holds `{blob: <hash>, size}` in place of the text. Smaller
   output stays in the event.
4. **Dedupe.** Same bytes, same hash, one row. A reread of an unchanged file
   adds no blob.
5. **Provenance stays.** A file view (`agentd/files.md`) never goes in a
   blob.
6. **Delete after compaction.** In the same transaction as
   `compaction_completed`, delete each blob that no event at or after the
   new head refers to. After the commit, delete each file in
   `<data>/outputs/` that no event at or after the new head refers to. A
   background job's files are not compaction's: agentd removes them once
   the job's item is in the log (`core/step.md`, "Backgrounded tools").
7. Model step output never goes in a blob. The agent's own messages stay in
   the log forever.
8. The prefix blob of `subsession_seeded` is the subsession's head
   (`core/context.md`), so rule 6 keeps it until a compaction of the
   subsession moves the head past it.
9. **Images.** A tool output with an image (`core/tools.md`, "`read` of an
   image") always puts the image bytes in `blobs`, raw, never as base64 in
   the event. The payload holds `{text, image: <hash>, media_type, size}`:
   `text` is the output text (short, so in the event), `size` the image's
   bytes. Context reads the blob and encodes it at each build, so a
   restart gives the same request bytes. Rules 1 and 3 apply to `text`
   only: the image is not cut. Rules 4 and 6 apply to the image blob as to
   any blob; the event refers to that one blob. A binary from before this
   rule reads the payload as `{text}`: the model sees the text line.

Inbox item bodies are not tool output. They stay in the event
(`core/inbox.md`).

### Projection tables

Tables derived from the log. Each one is written in the same transaction as
the event that changes it. Each one can be dropped and rebuilt from the log.
They exist so that common questions do not need a scan of the log.

| table | answers | changed by |
|---|---|---|
| `steps` | which steps are in flight, attempts per step | `step_started`, `step_completed`, `step_poisoned` |
| `inbox` | which items are pending, dedupe keys | `inbox_received`, `inbox_delivered`, `wake_decided` |
| `timers` | which timers are pending, next fire time | `timer_set`, `timer_cancelled`, timer fired |
| `state_versions` | each version of `state.md`, with its hash and cause | `state_changed` |
| `archive` | archive items, with their dates | `archive_added` |
| `files` | tracked files and their last view | step outputs with a `FileView`, `file_changed`, `state_changed`, `compaction_completed` |

Exact columns live with the module that owns each table.

### Event kinds (MVP)

High level. Exact payload types live with the module that writes them.

| kind | written by | payload (summary) |
|---|---|---|
| `agentd_started` | agentd/startup | binary version, definition version, recovery summary |
| `agentd_stopping` | agentd/loop | reason: update, operator, fatal |
| `definition_loaded` | agentd/startup | definition version and full text |
| `agent_paused` / `agent_resumed` | agentd/loop | by, reason |
| `alert_raised` | agentd | code, text (see "Alerts") |
| `step_started` | core/step | step kind, input, effect policy, attempt |
| `step_completed` | core/step | outcome, output, duration |
| `step_poisoned` | core/step | attempts, last error |
| `gateway_call_started` / `gateway_call_completed` | core/codemode | step, call number, tool, args, result (M5) |
| `hook_verdict` | core/hooks | hook point, hook, verdict, reason |
| `inbox_received` | core/inbox | item: source, sender, sent_at, dedupe key, body, meta |
| `wake_decided` | core/inbox | item, verdict, reason |
| `inbox_delivered` | core/inbox | items, `now`, rendered envelope text |
| `timer_set` / `timer_cancelled` | core/inbox | fire time, repeat, reason |
| `compaction_started` / `compaction_completed` / `compaction_failed` | core/compaction | reason, old head, new head, prefix, handoff |
| `state_changed` | agentd/files | hash, full text, cause |
| `archive_added` | core/compaction | text, about, from version |
| `file_changed` | agentd/files | path, old hash, new hash, size, mtime, cause |
| `events_purged` | core/log | seqs, reason (M3) |
| `subsession_started` | core/children (parent's log) | step_id, context, model, tools, worktree, unit (M7) |
| `subsession_seeded` | core/children (subsession's log, its first event) | parent, step_id, task, prefix blob (M7) |
| `subagent_started` / `subagent_ended` | core/children (parent's log) | name, definition version, reason (M7) |
| `app_event` | an app's own log, replicated into fleetd (`plans/self-hosted`, "The app bus") | app, app_version, event_type, thread, causation, data ("App events") |

Each kind names its group where it is defined (`kinds!`, `in Steps`;
`log::KindGroup`), for the dashboard log's filter (`fleetd/dashboard.md`,
"Agent log page"): Lifecycle (`agentd_*`, `definition_loaded`,
`agent_paused`/`agent_resumed`, `alert_raised`, `events_purged`), Steps
(`step_*`, `hook_verdict`), Gateway (`gateway_call_*`), Trigger
(`inbox_*`, `wake_decided`, `timer_*`), Context (`compaction_*`,
`state_changed`, `archive_added`, `file_changed`), Children
(`subsession_*`, `subagent_*`), App (`app_event`). A kind that names none
is in Other.

The M7 kinds ship by "Schema rollout": a binary reads them one release
before any binary writes them. No kind holds a child's step: the parent's
log holds no step of a child (`core/children.md`, invariant 5).

### App events (`app_event` v1)

An app that uses daffy as its backend keeps its own log in this file's
schema and replicates it to fleetd as a replica (`plans/self-hosted`,
"The app bus"). One kind covers every app, so a new app never needs a new
`daffy-core`: the app's own names live in the payload.

| field | type | in the index | meaning |
|---|---|---|---|
| `app` | string | no | the app's name, as the platform team added it |
| `app_version` | string | no | the app's release that wrote the event (`vN`), so a digest can compare `vN` with `vN+1` |
| `event_type` | string | yes | the app's own name for the event (`verify_release`, `page_view`), namespaced by the app |
| `thread` | string, optional | yes | ties the events of one conversation, release or check together |
| `causation` | object, optional | no | `{from?, depth}`: the seq of the daffy event or the task that caused this one, and how far it is from a person's ask |
| `data` | JSON | its strings | the app's own fields. At most `limits.app_event_bytes` |

Rules:

1. **The only kind an app writes.** A row of any other kind needs a newer
   `daffy-core` to read it, so fleetd refuses the push (`unknown_kind`) and
   `check_versions` never meets a kind it does not know.
2. **Two releases.** Release N decodes, upcasts and indexes `app_event` v1
   and writes none; release N+1 writes it ("Schema rollout"). CI runs
   binary N against a log that N+1 wrote, and binary N+1 against one that N
   wrote.
3. **Index.** `event_type`, `thread` and each string value of `data`, in
   the order the JSON holds them, joined by newlines and cut at
   `limits.app_event_index_bytes`. Numbers and booleans are not indexed: a
   search for `1` would match every event. The app's `data` as a whole is
   not indexed either, so a search for a key does not match every event.
4. **Size.** One payload is at most `limits.app_event_bytes`. A bigger one
   is refused (`too_large`), never cut: the replica's row hash must equal
   the app's row (`agentd/replication.md`), so fleetd may not rewrite it.
5. **No blobs.** An app's `data` stays in the event. A push that carries a
   blob is refused (`no_blobs`): the "Blobs" rules serve the model's
   context, and an app's log has no context.
6. **One `agent` row.** An app's replica has the schema above, with one
   `agent` row whose `name` is the app's name and whose `epoch` starts at
   1. A restore increments it as it does for an agent, so
   `Replica::accept` runs as it does for an agent.
7. **Retention.** fleetd keeps an app's replica as it keeps an agent's:
   nothing is deleted by default. The app's own `events_purged` is the only
   way a row leaves, and fleetd applies it as `agentd/replication.md`,
   "Purge", does. fleetd refuses a push that would take the replica over
   `replica.app_bytes` (`full`) and raises an alert; it never purges an
   app's rows on its own.
8. **Purge and the head.** An app's replica has no context to keep, so
   `purge` on it may rewrite an event at or after the head. An agent's may
   not (invariant 12), because its cached context would change. Whether
   this holds is not decided yet (`plans/self-hosted`, `open!`).

### Transactions

Events that must agree commit together. Within one transaction, events
are in this order:

| transaction | events, in order |
|---|---|
| receive | `inbox_received`, its `hook_verdict` events, `wake_decided` |
| model call | `inbox_delivered` (if items are pending), `step_started` |
| pre-step block | `hook_verdict` events, `step_completed{Blocked}` |
| step end | `post_step` `hook_verdict` events, `state_changed` and `file_changed{Step}` events, `step_completed` |
| boundary check | `state_changed` and `file_changed{External}` events, their `system` item |
| compaction end | `archive_added` events, `compaction_completed` |
| start | `definition_loaded` (if changed), `alert_raised` (if any), `agentd_started`, their `system` items |
| alert | `alert_raised`, its `system` item |

A `system` item is the receive transaction of a `system` item, nested in
the transaction of its cause.

### Alerts

An alert is the event `alert_raised{code, text}`, a `system` item with the
same text in the same transaction, and one line on agentd's stderr. From
M3, fleetd reads alerts from the replica and sends them to the operator.

| code | raised by | text |
|---|---|---|
| `poisoned` | core/step | `step <step_id> (<tool>) crashed agentd <n> times and will not run again.` |
| `paused` | agentd/loop | `agent paused by agentd: <reason>. Run 'daffy resume' after you fix the cause.` |
| `compaction_failed` | core/compaction | `<n> compactions failed in a row. Last error: <error>.` |
| `state_over_cap` | core/compaction | `state.md is <n> bytes after compaction. The limit is <limit>.` |
| `compaction_ineffective` | core/compaction | `the context is <n> tokens after compaction, not under compaction.compact_at (<compact_at>). Threshold compactions wait until the context reaches <rearm> tokens. Raise compaction.compact_at, or lower compaction.keep_tokens, limits.state_bytes, limits.handoff_bytes, identity or tools.enabled.` (`until the next compaction` when the context is at `compaction.max_tokens`) |
| `definition_invalid` | agentd/startup | `definition.toml is not valid. agentd uses version <version>. Errors: <errors>` |
| `context_plugin_failed` | core/context | `context.js failed at compaction <seq>: <error>. This context has the default system blocks until the next compaction. Fix context.js in the definition, then run daffy compact <agent>.` At a fresh subsession's seed, in the parent's log: `context.js failed at the seed of subsession <step_id>: <error>. That subsession has the default system blocks until its first compaction. Fix context.js in the definition: the next fresh subsession runs it again.` |
| `idle_continue_cap` | core/hooks | `on_idle hooks gave <n> continues. agentd skipped them and went idle.` |
| `channel_down` | core/channels | `channel <family> is down since <time>: <error>` |
| `disk_low` | core/log | `<path> has <n>% free. The limit is <limit>%.` |
| `fleetd_unreachable` | core/step | `fleetd is unreachable since <time>. Steps wait.` |
| `upstream_down` | core/step | `upstream <upstream> has failed since <time>: <last error>. Steps wait and go on when it answers; no action is needed.` |
| `definition_overwritten` | fleetd/definitions (agentd sync task, M3) | `definition.toml did not match fleetd version <version>. agentd wrote fleetd's version again. To change a definition, use daffy def push on the fleet VM.` |
| `replication_lag` | agentd/replication (M3) | `replication to fleetd is <n> events and <time> behind. Model calls wait for it. Check fleetd and the fleetd integration.` With 0 events queued (nothing waits): `no contact with fleetd for <time>, 0 events queued. Check the agent's VM and the fleetd integration.` |
| `replication_rejected` | agentd/replication (M3) | `fleetd rejected this log: <error>. agentd stopped sending. If this VM is a clone, stop it. If not, run daffy restore <agent> on the fleet VM.` |
| `unsent_reply` | agentd/loop (`core/inbox.md`, "Unsent replies") | `step <step_id> ended its turn with text and no send to <sources>. Only send reaches a channel, so no one saw: "<text>". To reply, send to the source.` The text is on one line, cut at 200 chars with `...`. |
| `model_refused` | core/step (`core/provider.md`, "Stop reasons") | `step <step_id>: the model refused to answer (upstream <upstream>). Nothing was sent; the next turn tells the model.` The parenthetical is left out when the provider names no upstream. |

## Functions

- `append(event) -> Seq`: write one event and commit. Returns its seq.
- `append_all(events) -> Vec<Seq>`: write several events in one transaction.
- `read(range) -> Vec<Event>`: events by seq range, upcast to current types.
- `tail(head) -> Vec<Event>`: events after the head. Used by context.
- `search(query, filters) -> Vec<Event>`: full-text search. Results keep their
  original `ts`.
- `in_flight() -> Vec<Step>`: steps with no `step_completed`. Used by recovery.
- `upcast(kind, v, payload) -> EventKind`: convert any old payload version to
  the current type.
- `put_blob(bytes) -> Hash`: insert if absent. Called in the transaction of
  the `step_completed` that refers to it.
- `get_blob(hash) -> Option<Bytes>`: used by context to render the tail.
- `gc_blobs(head)`: rule 6. Called by compaction.
- `check_integrity()`: called at startup after the lock. Runs SQLite
  `PRAGMA quick_check`, then makes sure that every blob that an event at
  or after the head refers to exists (invariant 10). On failure, agentd
  exits with code 7 (`db_corrupt`).
- `check_versions()`: called at startup after `check_integrity()`. Reads
  each distinct `(kind, v)` in the log. If this binary cannot upcast one of
  them, agentd exits with code 6 (`log_too_new`).
- `rebuild_projections()`: drop all projection tables and rebuild them from
  the log. Used by purge and replica rewrite. At startup, `open_projections()`
  rebuilds only the projections whose version in `projection_versions` is
  missing or differs.
- `purge(match, reason)`: M3. See "Purge".
- `check_disk()`: called at each step boundary, at most once a minute. If
  the filesystem of `<data>` has less free space than `limits.disk_alert`,
  raise `disk_low` once per hour.

### Schema rollout

A new `(kind, v)` ships in two releases (expand, then contract):

1. Release N can read and upcast the new `(kind, v)`. It still writes the
   old one.
2. Release N+1 writes the new `(kind, v)`.

Thus release N can read a log that N+1 wrote, and a rollback from N+1 to
N, or a boot of an older NixOS generation, does not stop agentd. CI runs
binary N against a log that binary N+1 wrote. `check_versions` stays as
the guard for a rollback of two or more releases.

This holds while N+1 added no migration. A newer schema is refused:
`Store::open` reads `PRAGMA user_version`, the count of migrations, and
fails with `log_too_new` (exit 6) when it is past this binary's. Such a
log can hold a payload this binary reads as another variant (an image
tool output as text, "Blobs" rule 9), and its next compaction would then
delete a blob that a later binary needs. One migration behind still
opens: startup step 5 migrates it. A release that writes such a payload
adds a migration for it, so an older binary refuses the log at open
instead of misreading it.

### Purge

From M3. The only way to remove a secret from the log.

`purge(match, reason)` finds each event before the head whose payload
contains `match`. In one transaction it:

1. Replaces each occurrence of `match` in those payloads with `[purged]`.
   It matches the text of each JSON string value as decoded, never a
   field name and never across JSON escaping. If a rewritten payload would
   not decode (the text is also a fixed value of the schema, such as a
   policy or a kind), nothing changes and the purge fails with code
   `invalid`.
2. Deletes the FTS rows of those events and indexes them again.
3. Appends `events_purged{seqs, reason}`. The event never holds `match`.

Events at or after the head are not changed, so the cached context does
not change. To purge text in the tail, the operator first runs a
compaction (`core/compaction.md`). The replica applies the same purge when
it gets `events_purged` (`agentd/replication.md`).

Two limits, by design:

- JSON inside a string value (a tool output of a JSON file) is text the
  agent saw, escapes and all. It is not decoded a second time: a secret
  with `"` or `\` in it is matched as that text shows it (`\"`).
- No blob is rewritten. Only the tail has blobs (rule 6): a match in a
  blob that an event in the tail refers to is in the tail (`conflict`),
  and the compaction that moves the head past that event deletes the blob,
  on the replica too. Files in `<data>/outputs/` and `<data>/bg/` are not
  the log; they go at the same compaction.

## Invariants

1. Nothing updates or deletes a row in `events`, except `purge`. Only
   `gc_blobs` deletes rows in `blobs`.
2. `seq` is strictly increasing and never reused.
3. `seq` is the only ordering. `ts` is information, not order: clocks can
   move backwards.
4. `step_id <= seq` when set.
5. Only agentd writes to the log. One agentd per DB. A child's agentd
   (`agentd subsession`, or a subagent's `agentd --parent`) writes only
   its own DB, never its parent's.
6. Every `(kind, v)` ever written can still be read by every later binary.
7. Schema migrations only add tables or columns. They never rewrite rows.
8. An event is visible to readers only after its transaction commits.
9. Every projection table equals the result of `rebuild_projections()` on the
   same log.
10. Every blob that an event at or after the head refers to exists, and its
    `hash` is the sha256 of its `bytes`.
11. A `step_completed` and the blob it refers to commit in one transaction.
12. `purge` never changes an event at or after the head.

## Failures

| Failure | Behavior |
|---|---|
| Disk full on append | agentd stops starting new steps and raises `disk_low`. It does not crash-loop. |
| Log has a `(kind, v)` this binary does not know | `check_versions` fails. agentd exits with code 6. With "Schema rollout", only a rollback of two or more releases causes this. |
| DB is from a newer binary (`user_version` past this binary's) | `Store::open` fails, before any read or write: the log can hold a payload this binary reads as another variant, and its next compaction would delete a blob a later binary needs. agentd exits with code 6 (`log_too_new`). One migration behind still opens: startup step 5 migrates it. |
| DB file corrupt | `check_integrity` fails. agentd exits with code 7. Before M3: no restore. From M3: the operator starts a restore from the fleetd replica (`agentd/replication.md`). A restore is never automatic, because a corrupt disk can also be a cloned disk (R12). |
| DB file missing | agentd exits with code 3 (`not_found`). The hint names `agentd init` (`agentd/startup.md`). agentd never makes a new agent at start. |
| Second agentd opens the same DB | Second process fails to start (exclusive lock). |
| WAL grows during a long read | SQLite checkpoints at its default threshold. agentd also runs `PRAGMA wal_checkpoint(TRUNCATE)` after each `compaction_completed`. |

## Tests

- Given a log written by binary version N, when binary N+1 starts, then every
  event reads and upcasts without error.
- Given a log written by binary N+1, when binary N starts, then it runs
  (schema rollout), unless N+1 added a migration: then N exits 6 before it
  appends.
- Given an append in progress, when the test kills the process, then the event
  is either fully present or absent.
- Given two processes, when both open the DB as agentd, then exactly one runs.
- Given a log with a `(kind, v)` that the binary does not know, when agentd
  starts, then it exits with code 6 before it appends any event.
- Given a DB file with a corrupt page, when agentd starts, then it exits with
  code 7 before it appends any event.
- Given a blob that an event after the head refers to is deleted, when
  agentd starts, then it exits with code 7.
- Given a search result, then it carries the original `ts` of the event.
- Given a 100 KB tool output, then the model sees the output cut at the cap
  with the cut marker, the stored blob is byte-identical to what the model
  saw, and the full output is at the path in the marker.
- Given two reads of an unchanged 10 KB file, then `blobs` has one row.
- Given a `read` of a 2 KB PNG, then `blobs` has its bytes under their
  hash, the event holds the text line and the hash and no base64, and
  after a restart `build` gives the same request bytes with the image.
- Given a compaction that moves the head past a `read` of a PNG, then its
  blob is gone.
- Given a compaction that moves the head past a read, then the blob is gone,
  and the read event still has its file view.
- Given a blob that an event after the new head refers to, when compaction
  runs, then the blob stays.
- Given a kill between the blob insert and the `step_completed` commit, then
  after restart neither one exists.
- Given any log, when the projections are dropped and rebuilt, then every
  projection table is identical to the table before the drop.
- Given every event kind, then its payload follows "Wire encoding": no
  `null`, timestamps as integers, hashes with `sha256:`.
- Given a secret in an inbox body before the head, when the operator purges
  it, then no event and no FTS row holds it, and the request bytes do not
  change.
- Given free space under `limits.disk_alert`, then the log has one
  `alert_raised{disk_low}` per hour.
- Given a log from before M7, when an M7 binary opens it, then the
  migration adds `agent.parent` as NULL, and no row changes.
- Given a subsession's DB, then its `agent` row has the subsession's path
  as `name` and the parent's path as `parent`, and its first event is
  `subsession_seeded`.
- Given a log with an `app_event` v1 row that binary N+1 wrote, when binary
  N starts, then it decodes, upcasts and indexes the row, and
  `check_versions` does not exit 6.
- Given a release-N binary, then it writes no `app_event`, and a release-N+1
  binary reads every event release N wrote.
- Given an `app_event` whose `data` holds a 10 KB string, when it is
  indexed, then `search` finds a word in it and the indexed text is at most
  `limits.app_event_index_bytes`.
- Given an `app_event` payload over `limits.app_event_bytes`, when an app
  pushes it, then fleetd answers `too_large` and the replica does not change.
- Given a push with a `blobs` entry, then fleetd answers `no_blobs`.
- Given an app's `events_purged` with a `rewrite` for a seq at or after the
  head, then the replica's row and its FTS row change, and the event is
  appended.
- Given a replica at `replica.app_bytes`, when an app pushes, then fleetd
  answers `full` and raises one alert.

## Config

| field | default | meaning |
|---|---|---|
| `limits.tool_output_lines` | 2000 | line cap on one tool result, and on one inbox item body |
| `limits.tool_output_bytes` | `50KB` | byte cap on one tool result, and on one inbox item body |
| `limits.blob_threshold` | `4KB` | output over this size goes in `blobs` |
| `limits.disk_alert` | 10% | free space on the `<data>` filesystem under which agentd raises `disk_low` |

App-replica bounds (`limits.app_event_bytes` = `64KB`,
`limits.app_event_index_bytes` = `8KB`) are fleetd/core settings rather
than per-agent definition fields (`plans/self-hosted`, "The app bus").

## Not in scope

- Replication to fleetd: `agentd/replication.md`.
- An app's replica on fleetd, its auth and its bounds: `plans/self-hosted`,
  "The app bus".
- Which events become context: `core/context.md`.
- Shared memory across agents.
- Search over blob content. `search` indexes events only.
