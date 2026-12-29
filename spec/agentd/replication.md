# agentd/replication

## Purpose

Each agentd pushes its log to fleetd as an append-only replica, as soon as
each transaction commits. The replica feeds the dashboard, alerts and the
model proxy check, and it is the only source for a restore. A log that does
not reach fleetd is loud: on both sides, and in the model path.

## Data

### Replica

fleetd keeps one SQLite file per agent: `/var/lib/fleetd/replicas/<agent>.db`.
It has the schema of `core/log.md` (`events`, `agent`, `blobs`, the FTS
index, the projections) and one more table:

```sql
CREATE TABLE replica (                 -- one row
  epoch           INTEGER NOT NULL,    -- the epoch fleetd accepts (R12)
  replicated_seq  INTEGER NOT NULL,    -- highest seq stored; 0 if none
  last_hash       TEXT NOT NULL,       -- row hash of event replicated_seq
  last_contact    INTEGER NOT NULL,    -- ms, last accepted request
  agent_seq       INTEGER NOT NULL     -- agentd's last seq, as it reported
);
```

From M7, each child has its own replica too (A6):
`/var/lib/fleetd/replicas/<path>.db`, where `<path>` is the child's
`x-daffy-agent` value (`core/children.md`, "Attribution"):
`replicas/<agent>/<name>.db` for a subagent,
`replicas/<agent>/sub-<step_id>.db` and
`replicas/<agent>/<name>/sub-<step_id>.db` for a subsession. fleetd
keeps a child's replica after the child ends, as an agent's: nothing is
deleted by default.

The replica uses the code of `daffy-core` to write and read: the same
upcast, the same projections and the same FTS rules. A projection in the
replica equals the agent's own.

Row hash: sha256 of the canonical JSON `[seq, ts, kind, v, source,
step_id, payload]` of one `events` row.

### Push

agentd → fleetd through the `fleetd` peer integration (`agentd/vm.md`).
fleetd knows the agent from `X-Exedev-Source-Vm`, and which log from
`x-daffy-agent` (M7): the path of the log's agent. With no
`x-daffy-agent`, the log is the VM's agent's. Every child pushes its own
log in its own task (a subagent's agentd, and `agentd subsession`), with
its own path.

```
POST /v1/replica
{
  "epoch": 3,
  "agent": {"name": "pm", "created_at": …},     // the log's agent row; a child's has parent
  "after": {"seq": 1200, "hash": "sha256:…"},   // agentd's row at replicated_seq
  "events": [ {seq, ts, kind, v, source, step_id, payload}, … ],
  "blobs": [ {hash, size, bytes_b64}, … ],      // blobs that these events refer to
  "rewrites": [ {seq, payload}, … ],            // see "Purge"
  "agent_seq": 1260                             // agentd's last committed seq
}
200 {"replicated_seq": 1260, "last_hash": "sha256:…"}
409 {"error": "behind" | "diverged" | "stale_epoch" | "wrong_agent", "code": …, "replicated_seq": n, "last_hash": …, "hint": …}
```

Both answers carry `last_hash`, the row hash at `replicated_seq`: agentd
takes it as its next `after` and never recomputes it. The restore file
also holds a `restores` row (`epoch, replicated_seq, agent_seq,
restored_at`, log migration 3); the first start on it names the lost seqs
`replicated_seq + 1` to `agent_seq` (the last seq fleetd heard of).

fleetd accepts a request if, in this order:

1. `X-Exedev-Source-Vm` is an agent in `agents`. `x-daffy-agent` names
   that agent or a descendant of it (`core/children.md`, invariant 8).
   The `agent.name` in the first request (seq 1) is that path, and a
   child's `agent.parent` is the path without its last part. Else
   `wrong_agent`. A procedure run's VM (caller `Run`) names an agent
   call's log, `run-<id>/c<n>-<k>` (`run-<id>/e<epoch>-c<n>-<k>` from
   epoch 2) with parent `run-<id>`
   (`fleetd/procedures.md`, "Data").
2. `epoch` equals `replica.epoch`. Else `stale_epoch`.
3. `after.seq` equals `replicated_seq` and `after.hash` equals
   `last_hash`. A lower `after.seq` with a matching row hash is a resend:
   fleetd answers 200 and ignores the events it has; each of them must
   equal its row, except the seqs this push rewrites, else `diverged`.
   Else, `after.seq` above `replicated_seq` → `behind`; a row hash that
   differs → `diverged`.
4. `events` have contiguous `seq` from `after.seq + 1`.

It then writes, in one transaction: the events, their projection rows and
FTS rows, the blobs, the rewrites, and the `replica` row. A request with no
events is a heartbeat: it updates `last_contact` and `agent_seq`.

An agent without a replica file gets one at its first push that passes
the checks, against an empty replica that accepts that push's `epoch`. A
refused push changes nothing: no file, no `last_contact`. Thus a clone on
a VM whose name is another agent's gets `wrong_agent`, and fleetd makes no
replica under that name.

### The replication task in agentd

From M3, on a VM. One task, started at `agentd/startup.md` step 8, before
recovery: recovery events replicate too.

1. On start: `GET /v1/replica/state` (with the log's `x-daffy-agent`)
   gives `{epoch, replicated_seq, last_hash}`. If `epoch` is higher than
   the local one, or the hash of the local row at `replicated_seq`
   differs, stop and raise `replication_rejected` (see "Failures"). Never
   send.
2. Wake on each commit (an in-process notify from `log::append_all`), and
   at least every `replication.heartbeat`.
3. Send every event after the acknowledged seq, oldest first, up to
   `replication.batch_bytes` per request. Send the next batch at once.
4. On 409 `behind`, set the acknowledged seq to `replicated_seq` from the
   response and go to 3. On 409 `diverged` to a resend (`after.seq` below
   the response's `replicated_seq`), do the check of step 1 with the
   response's `replicated_seq` and `last_hash`: a purge since the first
   send can rewrite rows that fleetd has, before their `events_purged`
   reaches fleetd. If the check passes, set the acknowledged row to the
   response's and go to 3. On any other 409, stop and raise
   `replication_rejected`.
5. On a transport error or 5xx: retry with backoff, 1 s doubled, ceiling
   60 s, no limit.

The task reads the log. It never writes events, except the alerts below.
The log's commit path never waits for replication.

### Lag

Lag is `agent_seq - replicated_seq` in events, and `now - first
unacknowledged event's ts` in time.

- agentd raises `replication_lag` once when its time lag passes
  `replication.lag_alert`, and the alert text says when it recovers.
- fleetd raises `replication_lag` for the agent when `now - last_contact`
  or the time lag passes `replication.lag_alert` (`fleetd/supervision.md`).
  fleetd does not have the first event it lacks, so its time lag is a
  lower bound: `now` minus the first accepted push whose `agent_seq` was
  past `replicated_seq`, kept while `replicated_seq` stays below that
  push's `agent_seq`. With 0 events queued (fleetd has every event the
  agent reported) no model call waits, so its text says
  `no contact with fleetd for <time>, 0 events queued` (daffy-269ecd).
- The model proxy waits on the replica (`fleetd/model-proxy.md`, check 4).
  A lag thus stops model calls, not the log.

### Purge (O16)

`log::purge` (`core/log.md`) rewrites payloads before the head and appends
`events_purged{seqs, reason}`. The next push carries the new payload of
each rewritten seq in `rewrites`, in the same request as the
`events_purged` event. fleetd checks that the set of `rewrites` seqs
equals the event's `seqs` and that each seq is at most `replicated_seq`.
It writes the payloads, reindexes FTS for them, and recomputes `last_hash`
if the last row changed. The match text never leaves the agent's VM.

A purge rewrites no blob (`core/log.md`, "Purge"). The replica applies
"Blobs" rule 6 as the agent does: a push that holds a
`compaction_completed` deletes, in its transaction, each blob that no
event at or after the new head refers to.

A purge can come between a push that fleetd stored and its resend (the
answer was lost). The resend then holds rewritten rows without their
`events_purged` (a batch ends before it), and fleetd answers `diverged`.
agentd goes on from fleetd's row (task step 4), and the next push carries
the `events_purged` and its `rewrites`.

### Restore (O5)

Never automatic. A corrupt DB (exit 7) or a lost disk.

1. On the fleet VM: `daffy restore <agent>`. fleetd increments
   `replica.epoch` and prints `replicated_seq` and the time of that event:
   events after it are lost.
2. On the agent VM: `sudo daffy-restore`. It stops `agentd.service`, moves
   `agent.db` to `agent.db.broken-<time>`, downloads the replica with
   `GET /v1/replica/restore` from `daffy.fleetdUrl` (default
   `https://fleetd.int.exe.xyz`, as agentd's `--fleetd`), sets `agent.epoch` to the new epoch, and
   starts agentd. fleetd answers 409 to the download until step 1 ran.
   The download is of the log that `x-daffy-agent` names (the VM's
   agent's without it), checked as check 1 of a push: another value is
   409 `wrong_agent`.
3. agentd starts on the normal path: projection rebuild, recovery, file
   check (`agentd/startup.md`). The `system` item for the start says the
   seqs that were lost.

After a restore, seq values above the old `replicated_seq` repeat.
Idempotency keys hold the epoch (O22), so they do not.

A subsession's replica is never restored: a subsession is never resumed
(A5).

### A child's data directory

A subsession's log, and an ended subagent's, leaves the VM only through
its replica. agentd removes a child's data directory only once fleetd has
every event of its log: `GET /v1/replica/state` for the child's path
gives a `replicated_seq` equal to the child's last seq (`agent_seq`).
The child's own task is gone once its unit is: a subsession killed or
lost, or one that ended while fleetd was down, leaves committed events
that fleetd lacks. So each clean pushes that tail itself, as the child
(`x-daffy-agent` = the child's path), from fleetd's row, in batches of
1 MB, as task steps 1-4 do, and removes the directory once fleetd has
every event. A failure (fleetd down, a refusal, a log rejected before)
is one line on agentd's stderr, `agentd: cannot push the log of <path>
to fleetd: <error>`, and the next clean tries again. Until then the
directory stays, across restarts of agentd (`core/children.md`,
invariant 6). A directory with no log (a
subsession killed before its log was whole) goes at once. Only "no
`agent.db` in the directory" is no log. A log that is there but does not
open or read (its permissions, corruption, a lock, an IO error) keeps the
directory, and each clean writes to agentd's stderr: `agentd: cannot
read the log in <dir>: <error> (<code>). The directory stays.` with a
hint to fix or restore its `agent.db`. The directory goes once the log
opens and fleetd has every event. So does an ended subagent's directory
whose `sub/` cannot be listed: it may hold a subsession's directory.
A removal is one rename: the directory `<name>` becomes `.gone-<name>`
beside it, which agentd then removes. A kill in a removal file by file
would leave a part of the directory: its `agent.db` gone and the rest
there, a child recorded with no log (daffy-68ccc9). A kill now leaves the
directory whole, or only `.gone-<name>`, which is no child and which the
next clean removes first.

## Functions

- `replicate()`: the task above.
- `accept(agent, req) -> Result<Seq, Reject>`: fleetd's checks and write.
- `row_hash(event_row) -> Hash`.
- `restore_file(agent) -> Path`: a consistent copy of the replica
  (`VACUUM INTO`), with the new epoch in `agent`.

## Invariants

1. The replica's events for seq 1..`replicated_seq` equal the agent's
   rows, byte for byte, except purged payloads, which equal the agent's
   rewritten payloads.
2. `replicated_seq` never decreases, except in a restore.
3. fleetd accepts writes from one epoch per agent: the current one.
4. An agentd that sees a higher epoch or a diverged row never sends again
   until the operator acts.
5. The commit of an event never waits for replication.
6. Every replica projection equals a rebuild from the replica's events.
7. The match text of a purge is never in a request.
8. A child's data directory is removed only after its replica has every
   event of its log (M7).

## Failures

| Failure | Behavior |
|---|---|
| fleetd down | The task retries. agentd keeps appending. After fleetd starts, the backlog goes in batches. Model calls wait (unreachable). |
| Network flaps mid-request | A resend: fleetd ignores events it has. |
| A purge between a lost answer and its resend | `diverged` to the resend. agentd checks fleetd's row as at start and goes on from it (task step 4). |
| Clone of an agent's disk on a VM with another name (`exe.dev cp`) | `wrong_agent`: the VM name is not the agent. The clone raises `replication_rejected`, and its model calls fail check 1 of the proxy. If that name is another agent's, fleetd makes no replica for it. |
| A clone that takes the agent's name after the original VM is gone | The clone's rows diverge as soon as both wrote, or the operator restored with a new epoch: `diverged` or `stale_epoch`. Both stop the clone. |
| An old disk after a restore | `stale_epoch`. It stops. |
| Replica file corrupt | fleetd answers 500 `db_corrupt` and raises `replica_corrupt` once per episode: the file fails to open or read. `daffy replica rebuild <agent>` deletes it and sets `replicated_seq` to 0 with the same epoch; the agent sends its whole log again. |
| Disk full on the fleet VM | fleetd answers 507. agentd retries. fleetd alerts. |

### Alerts

| code | raised by | text |
|---|---|---|
| `replication_lag` | agentd, fleetd | `replication to fleetd is <n> events and <time> behind. Model calls wait for it. Check fleetd and the fleetd integration.` With 0 events queued: `no contact with fleetd for <time>, 0 events queued. Check the agent's VM and the fleetd integration.` |
| `replica_corrupt` | fleetd | `the replica of <agent> is corrupt (<error>). fleetd refuses its pushes, so its model calls wait. Run daffy replica rebuild <agent> on the fleet VM: the agent then sends its whole log again.` |
| `replication_rejected` | agentd | `fleetd rejected this log: <error>. agentd stopped sending. If this VM is a clone, stop it. If not, run daffy restore <agent> on the fleet VM.` |

## Tests

- Given an agent and fleetd, when the agent appends 100 events, then the
  replica's rows equal the agent's rows, and its projections equal a
  rebuild.
- Given fleetd stopped for 10 minutes while the agent runs, when fleetd
  starts, then `replicated_seq` reaches the agent's last seq, and no event
  is missing or twice (M3 test 6).
- Given a fleetd that loses each response, then agentd resends, and the
  replica has each event once.
- Given replication lag over `replication.lag_alert`, then fleetd raises
  `replication_lag` for the agent (M3 test 7), and agentd raises it too.
- Given a silent agent whose events are all on fleetd (0 queued), then
  fleetd's `replication_lag` says `no contact with fleetd for <time>, 0
  events queued`, and not that model calls wait (daffy-269ecd). Given
  events queued, its text says how many and that model calls wait.
- Given a copy of agent `a`'s DB on VM `b`, when agentd on `b` starts,
  then fleetd answers `wrong_agent`, and `b` raises
  `replication_rejected` and sends nothing more (M3 test 8). If `b` is an
  agent with no replica yet, fleetd makes none for it, and `b`'s own log
  makes it later.
- Given a restore that sets epoch 2, when an agentd with epoch 1 sends,
  then fleetd answers `stale_epoch`, and the replica does not change
  (M3 test 8).
- Given a local row at `replicated_seq` that differs from the replica,
  then agentd raises `replication_rejected` at start and sends nothing.
- Given a secret in an event before the head, when the operator runs
  `daffy purge`, then neither the agent's log, the replica, nor any FTS
  index holds it, and no replication request held it (M3 test 16).
- Given a push that fleetd stored but whose answer was lost, and a purge
  of a row in it before the resend, then agentd goes on from fleetd's
  row, the replica gets the rewrite, and no `replication_rejected` is
  raised.
- Given an event with a blob, then the replica has the blob.
- Given a compaction that moves the head past a blob's event, then after
  the next push the replica has no such blob.
- Given a replica file that is not SQLite, then fleetd raises one
  `replica_corrupt`, a push gets 500 `db_corrupt`, and after `daffy replica
  rebuild` the push is accepted.
- Given `daffy restore` and `daffy-restore`, then agentd starts with the
  new epoch, its log equals the replica, and the `system` item names the
  lost seqs.
- Given the kill harness with replication on, then after each restart
  invariant 1 holds.
- Given an agent with 3 subsessions and a subagent, then fleetd has one
  replica per child, at its path, and each equals the child's log (M7
  done-when 8).
- Given a push whose `x-daffy-agent` names an agent of another VM, then
  fleetd answers `wrong_agent` and makes no replica file.
- Given a subsession that ended while fleetd was down, then its data
  directory stays until its replica has every event, and is removed after.

## Config

| field | default | meaning |
|---|---|---|
| `replication.heartbeat` | `30s` | longest time between two requests |
| `replication.batch_bytes` | `"1MB"` | largest request body |
| `replication.lag_alert` | `2m` | time lag that raises `replication_lag` |

## Not in scope

- Replicas of fleetd itself: exe.dev keeps the disk (`fleetd/supervision.md`).
- Streaming the replica to the dashboard: `fleetd/dashboard.md` (M4).
- Removing an agent and its replica: post-MVP.
