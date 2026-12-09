//! [`Replica`]: fleetd's copy of one agent's log
//! (`/var/lib/fleetd/replicas/<agent>.db`). The log's schema, written with
//! the log's code (upcast, projections, search index), plus one table.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::{AcceptError, Accepted, Push, Refusal, Reject, State};
use crate::children::ChildPath;
use crate::log::{Agent, LogError, Row, Store, purged_seqs};
use crate::step::StepsTable;
use crate::{Clock, Hash, Seq, Timestamp};

const TABLE: &str = "CREATE TABLE replica (
  epoch          INTEGER NOT NULL,
  replicated_seq INTEGER NOT NULL,
  last_hash      TEXT    NOT NULL,
  last_contact   INTEGER NOT NULL,
  agent_seq      INTEGER NOT NULL
)";

/// The `replica` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplicaRow {
    /// The epoch fleetd accepts (R12).
    pub epoch: u64,
    /// The highest seq stored; 0 if none.
    pub replicated_seq: Seq,
    /// [`Row::hash`] of event `replicated_seq`.
    pub last_hash: Hash,
    /// The last accepted request.
    pub last_contact: Timestamp,
    /// agentd's last seq, as it reported.
    pub agent_seq: Seq,
}

impl ReplicaRow {
    /// The `GET /v1/replica/state` body.
    #[must_use]
    pub fn state(&self) -> State {
        State {
            epoch: Some(self.epoch),
            replicated_seq: self.replicated_seq,
            last_hash: self.last_hash.clone(),
        }
    }
}

/// The answer of `daffy restore <agent>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Restore {
    /// The new epoch.
    pub epoch: u64,
    /// The last event a restore gives back; later ones are lost.
    pub replicated_seq: Seq,
    /// The `ts` of that event; `None` when the replica has none.
    pub ts: Option<Timestamp>,
}

/// One agent's replica, opened by fleetd, its only writer.
pub struct Replica {
    store: Store,
    clock: Arc<dyn Clock>,
}

fn to_i64(n: u64) -> Result<i64, LogError> {
    i64::try_from(n).map_err(|_| LogError::Storage { detail: format!("{n} is out of range") })
}

fn read_row(db: &Connection) -> Result<ReplicaRow, LogError> {
    let row = db
        .query_row(
            "SELECT epoch, replicated_seq, last_hash, last_contact, agent_seq FROM replica",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| LogError::Corrupt { detail: "the replica row is missing".into() })?;
    let n = |v: i64| u64::try_from(v).unwrap_or(0);
    let last_hash = row
        .2
        .parse()
        .map_err(|e| LogError::Corrupt { detail: format!("replica.last_hash: {e}") })?;
    Ok(ReplicaRow {
        epoch: n(row.0),
        replicated_seq: Seq(n(row.1)),
        last_hash,
        last_contact: Timestamp(row.3),
        agent_seq: Seq(n(row.4)),
    })
}

impl Replica {
    /// Makes an empty replica at `path` that accepts `epoch`. The first
    /// accepted push writes its `agent` row.
    ///
    /// # Errors
    ///
    /// [`LogError::Exists`] when a file is at `path`; SQLite failures.
    pub fn create(path: &Path, epoch: u64, clock: Arc<dyn Clock>) -> Result<Self, LogError> {
        let mut store = Store::create_empty(path, clock.clone())?;
        store.add_projection(Box::new(StepsTable));
        let now = clock.now().as_millis();
        store.transaction(|tx| {
            tx.db().execute_batch(TABLE)?;
            tx.db().execute(
                "INSERT INTO replica VALUES (?1, 0, ?2, ?3, 0)",
                params![to_i64(epoch)?, Row::none_hash().as_str(), now],
            )?;
            Ok(())
        })?;
        Ok(Self { store, clock })
    }

    /// Opens the replica at `path` and checks it as agentd checks its DB.
    ///
    /// # Errors
    ///
    /// [`LogError::NotFound`]; [`LogError::Corrupt`] when a check fails;
    /// [`LogError::TooNew`] when the agent wrote kinds this fleetd cannot
    /// read.
    pub fn open(path: &Path, clock: Arc<dyn Clock>) -> Result<Self, LogError> {
        let mut store = Store::open(path, clock.clone())?;
        store.check_integrity()?;
        store.check_versions()?;
        store.migrate()?;
        read_row(store.db())?;
        store.add_projection(Box::new(StepsTable));
        store.open_projections()?;
        Ok(Self { store, clock })
    }

    /// The `replica` row.
    ///
    /// # Errors
    ///
    /// SQLite failures; [`LogError::Corrupt`] without the row.
    pub fn row(&self) -> Result<ReplicaRow, LogError> {
        read_row(self.store.db())
    }

    /// The log, for reads (projections, search). Never write through it.
    #[must_use]
    pub fn store(&mut self) -> &mut Store {
        &mut self.store
    }

    /// `accept(agent, req)`: the checks of `agentd/replication.md`, "Push",
    /// in order, then one transaction with the new events, their blobs, the
    /// rewrites and the `replica` row. A push with no events is a
    /// heartbeat; a resend stores only the events the replica lacks.
    ///
    /// # Errors
    ///
    /// [`AcceptError::Refused`] (nothing changes, `last_contact` neither),
    /// [`AcceptError::Invalid`], [`AcceptError::Log`].
    pub fn accept(&mut self, caller: &str, push: &Push) -> Result<Accepted, AcceptError> {
        let row = self.row()?;
        let agent = self.store.db().query_row("SELECT name FROM agent", [], |r| r.get(0));
        let agent: Option<String> = agent.optional().map_err(LogError::from)?;
        let refuse = |why| Err(AcceptError::Refused(Box::new(Refusal::new(why, &row, caller))));
        if let Some(why) = refusal(&row, agent.as_deref(), caller, push, |s| self.hash_at(s))? {
            return refuse(why);
        }
        let rewrites = rewrites(push)?;
        // 4. Contiguous seqs from `after.seq + 1`.
        let mut want = push.after.seq.next();
        for e in &push.events {
            if e.seq != want {
                return Err(AcceptError::Invalid(format!("event {} where {want} was due", e.seq)));
            }
            want = want.next();
        }
        // Each event the replica has is the same row, except the seqs this
        // push rewrites. A purge after the first send also changes rows
        // whose `events_purged` is not in this push: agentd tells that from
        // a clone with [`super::resume`].
        for e in push.events.iter().filter(|e| e.seq <= row.replicated_seq) {
            if !rewrites.contains_key(&e.seq) && self.hash_at(e.seq)? != e.hash() {
                return refuse(Reject::Diverged);
            }
        }
        let blobs = blobs(push)?;
        self.write(caller, push, &row, &rewrites, &blobs)
    }

    fn write(
        &mut self,
        caller: &str,
        push: &Push,
        row: &ReplicaRow,
        rewrites: &BTreeMap<Seq, &str>,
        blobs: &[Vec<u8>],
    ) -> Result<Accepted, AcceptError> {
        let now = self.clock.now();
        let epoch = row.epoch;
        let accepted = self.store.transaction(|tx| {
            for e in push.events.iter().filter(|e| e.seq > row.replicated_seq) {
                tx.insert_row(e)?;
            }
            for bytes in blobs {
                tx.put_blob(bytes)?;
            }
            for (seq, payload) in rewrites {
                tx.rewrite(*seq, payload)?;
            }
            if !rewrites.is_empty() {
                tx.rebuild_projections()?;
            }
            // `core/log.md`, "Blobs", rule 6, as the agent did: a blob that
            // no event at or after the new head refers to goes, and with it
            // any secret it held (`daffy purge` rewrites no blob).
            let mut new = push.events.iter().filter(|e| e.seq > row.replicated_seq);
            if new.any(|e| e.kind == "compaction_completed") {
                tx.gc_blobs_at_head()?;
            }
            let old: Option<(i64, i64)> = tx
                .db()
                .query_row("SELECT epoch, created_at FROM agent", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            if old.is_none_or(|(e, _)| u64::try_from(e).ok() != Some(epoch)) {
                let created_at = old.map_or(push.agent.created_at, |(_, c)| Timestamp(c));
                let parent = push.agent.parent.clone();
                tx.set_agent(&Agent { name: caller.to_owned(), epoch, created_at, parent })?;
            }
            let last = push.events.last().map_or(row.replicated_seq, |e| e.seq);
            let replicated_seq = last.max(row.replicated_seq);
            let last_hash = hash_on(tx.db(), replicated_seq)?;
            tx.db().execute(
                "UPDATE replica SET replicated_seq = ?1, last_hash = ?2, last_contact = ?3,
                 agent_seq = ?4",
                params![
                    to_i64(replicated_seq.get())?,
                    last_hash.as_str(),
                    now.as_millis(),
                    to_i64(push.agent_seq.get())?
                ],
            )?;
            Ok(Accepted { replicated_seq, last_hash })
        })?;
        Ok(accepted)
    }

    fn hash_at(&self, seq: Seq) -> Result<Hash, LogError> {
        hash_on(self.store.db(), seq)
    }

    /// The checks of [`Replica::accept`] against a replica that does not
    /// exist yet: an empty one that accepts `push.epoch`. fleetd makes an
    /// agent's replica file only for a push that passes them, so a clone of
    /// another agent's disk on a VM with a known name leaves no file there.
    ///
    /// # Errors
    ///
    /// [`AcceptError::Refused`]: `wrong_agent`, `behind` or `diverged`.
    pub fn check_new(caller: &str, push: &Push) -> Result<(), AcceptError> {
        let row = ReplicaRow {
            epoch: push.epoch,
            replicated_seq: Seq(0),
            last_hash: Row::none_hash(),
            last_contact: Timestamp(0),
            agent_seq: Seq(0),
        };
        match refusal(&row, None, caller, push, |_| Ok(Row::none_hash()))? {
            Some(why) => Err(AcceptError::Refused(Box::new(Refusal::new(why, &row, caller)))),
            None => Ok(()),
        }
    }

    /// Step 1 of a restore (`daffy restore <agent>`): the next epoch. From
    /// now on fleetd refuses the old one, and [`Replica::restore_file`]
    /// serves the replica until the agent pushes with the new epoch.
    ///
    /// # Errors
    ///
    /// [`AcceptError::Invalid`] when the agent never pushed (nothing to
    /// restore); SQLite failures.
    pub fn restore(&mut self) -> Result<Restore, AcceptError> {
        if !self.has_agent()? {
            return Err(AcceptError::Invalid(
                "the agent never sent its log: nothing to restore".into(),
            ));
        }
        let row = self.row()?;
        self.store.transaction(|tx| {
            tx.db().execute("UPDATE replica SET epoch = epoch + 1", [])?;
            Ok(())
        })?;
        let ts = self.store.row(row.replicated_seq)?.map(|r| r.ts);
        Ok(Restore { epoch: row.epoch + 1, replicated_seq: row.replicated_seq, ts })
    }

    /// Whether a restore ran and the agent has not pushed with its epoch
    /// yet: only then is there a file to download.
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn restore_pending(&self) -> Result<bool, LogError> {
        let epoch: Option<i64> =
            self.store.db().query_row("SELECT epoch FROM agent", [], |r| r.get(0)).optional()?;
        let row = self.row()?;
        Ok(epoch.is_some_and(|e| u64::try_from(e).ok() != Some(row.epoch)))
    }

    /// `restore_file(agent)`: a consistent copy of the replica at `dest`
    /// (`VACUUM INTO`) as an agent DB: the new epoch in `agent`, a
    /// `restores` row that names the lost seqs, no `replica` table.
    ///
    /// # Errors
    ///
    /// SQLite and IO failures; `dest` must not exist.
    pub fn restore_file(&self, dest: &Path) -> Result<(), LogError> {
        let row = self.row()?;
        let shown = dest.to_string_lossy();
        self.store.db().execute("VACUUM INTO ?1", [shown.as_ref()])?;
        let mut copy = Connection::open(dest)?;
        let tx = copy.transaction()?;
        tx.execute("UPDATE agent SET epoch = ?1", [to_i64(row.epoch)?])?;
        tx.execute(
            "INSERT INTO restores (epoch, replicated_seq, agent_seq, restored_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                to_i64(row.epoch)?,
                to_i64(row.replicated_seq.get())?,
                to_i64(row.agent_seq.get())?,
                self.clock.now().as_millis()
            ],
        )?;
        tx.execute_batch("DROP TABLE replica")?;
        tx.commit()?;
        Ok(())
    }

    fn has_agent(&self) -> Result<bool, LogError> {
        let n: i64 = self.store.db().query_row("SELECT COUNT(*) FROM agent", [], |r| r.get(0))?;
        Ok(n > 0)
    }
}

/// Checks 1 to 3 of a push on a replica in `row` whose log is `stored`'s
/// (`None` before the first push), `hash_at` its row hashes.
fn refusal(
    row: &ReplicaRow,
    stored: Option<&str>,
    caller: &str,
    push: &Push,
    hash_at: impl Fn(Seq) -> Result<Hash, LogError>,
) -> Result<Option<Reject>, LogError> {
    // 1. The log is the caller's: the VM's agent, or a child whose parent
    // is its path without the last part (M7).
    let parent = ChildPath::parse(caller).ok().and_then(|p| p.parent()).map(|p| p.to_string());
    if push.agent.name != caller
        || push.agent.parent != parent
        || stored.is_some_and(|a| a != caller)
    {
        return Ok(Some(Reject::WrongAgent));
    }
    // 2. The epoch fleetd accepts.
    if push.epoch != row.epoch {
        return Ok(Some(Reject::StaleEpoch));
    }
    // 3. The push starts at a row the replica has, with its hash.
    if push.after.seq > row.replicated_seq {
        return Ok(Some(Reject::Behind));
    }
    if hash_at(push.after.seq)? != push.after.hash {
        return Ok(Some(Reject::Diverged));
    }
    Ok(None)
}

/// The hash of the row at `seq` on `db`; [`Row::none_hash`] at 0 or for a
/// missing row.
fn hash_on(db: &Connection, seq: Seq) -> Result<Hash, LogError> {
    if seq.get() == 0 {
        return Ok(Row::none_hash());
    }
    Ok(crate::log::row_on(db, seq)?.map_or_else(Row::none_hash, |r| r.hash()))
}

/// The rewrites by seq, checked against the push's `events_purged`: the
/// same seqs, each before its `events_purged`.
fn rewrites(push: &Push) -> Result<BTreeMap<Seq, &str>, AcceptError> {
    let mut purged = BTreeSet::new();
    for e in &push.events {
        for seq in purged_seqs(e)?.unwrap_or_default() {
            if seq >= e.seq {
                return Err(AcceptError::Invalid(format!(
                    "events_purged {} lists seq {seq}, which is not before it",
                    e.seq
                )));
            }
            purged.insert(seq);
        }
    }
    let map: BTreeMap<Seq, &str> =
        push.rewrites.iter().map(|r| (r.seq, r.payload.as_str())).collect();
    if map.keys().copied().collect::<BTreeSet<_>>() != purged {
        return Err(AcceptError::Invalid(
            "the rewrites are not the seqs of the push's events_purged".into(),
        ));
    }
    Ok(map)
}

/// The push's blobs, decoded and checked against their hashes.
fn blobs(push: &Push) -> Result<Vec<Vec<u8>>, AcceptError> {
    push.blobs
        .iter()
        .map(|b| {
            let bytes = STANDARD
                .decode(&b.bytes_b64)
                .map_err(|e| AcceptError::Invalid(format!("blob {}: {e}", b.hash)))?;
            if Hash::of(&bytes) != b.hash || bytes.len() as u64 != b.size {
                return Err(AcceptError::Invalid(format!("blob {}: other bytes", b.hash)));
            }
            Ok(bytes)
        })
        .collect()
}
