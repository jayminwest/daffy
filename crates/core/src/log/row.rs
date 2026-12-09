//! [`Row`]: one `events` row as stored, its payload not decoded. The unit
//! of replication (`agentd/replication.md`): agentd sends rows, and the
//! replica stores them byte for byte. Also the payload rewrites of a purge
//! (`core/log.md`, "Purge") and the `restores` table of a restored DB.

use rusqlite::{OptionalExtension, Row as SqlRow, params};
use serde::{Deserialize, Serialize};

use super::blobs::{blob_ref, decode};
use super::{Event, EventKind, LogError, Result, Source, Store, Tx, projection};
use crate::{Hash, Seq, Timestamp};

/// One `events` row: the columns as SQLite holds them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub seq: Seq,
    pub ts: Timestamp,
    pub kind: String,
    pub v: u32,
    pub source: String,
    pub step_id: Option<Seq>,
    /// The payload JSON text, exactly as stored.
    pub payload: String,
}

/// The newest `restores` row of a DB that a restore made, while no event
/// came after the restored ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    pub epoch: u64,
    /// The last event in the restored DB.
    pub replicated_seq: Seq,
    /// agentd's last seq as fleetd last heard it: the events after
    /// `replicated_seq` up to it are lost.
    pub agent_seq: Seq,
}

fn to_i64(n: u64) -> Result<i64> {
    i64::try_from(n).map_err(|_| LogError::Storage { detail: format!("{n} is out of range") })
}

fn seq_of(n: i64) -> Seq {
    Seq(u64::try_from(n).unwrap_or(0))
}

const SELECT: &str = "SELECT seq, ts, kind, v, source, step_id, payload FROM events";

fn decode_row(r: &SqlRow<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        seq: seq_of(r.get(0)?),
        ts: Timestamp(r.get(1)?),
        kind: r.get(2)?,
        v: r.get(3)?,
        source: r.get(4)?,
        step_id: r.get::<_, Option<i64>>(5)?.map(seq_of),
        payload: r.get(6)?,
    })
}

/// The row at `seq` on `db` (a transaction's connection), if any.
pub(crate) fn row_on(db: &rusqlite::Connection, seq: Seq) -> Result<Option<Row>> {
    let mut stmt = db.prepare_cached(&format!("{SELECT} WHERE seq = ?1"))?;
    Ok(stmt.query_row([to_i64(seq.get())?], decode_row).optional()?)
}

impl Row {
    /// The row hash: sha256 of the canonical JSON `[seq, ts, kind, v,
    /// source, step_id, payload]`, payload as its stored text.
    #[must_use]
    pub fn hash(&self) -> Hash {
        let canonical = serde_json::json!([
            self.seq,
            self.ts,
            self.kind,
            self.v,
            self.source,
            self.step_id,
            self.payload
        ]);
        Hash::of(canonical.to_string().as_bytes())
    }

    /// The hash that stands for "no row": the hash at seq 0.
    #[must_use]
    pub fn none_hash() -> Hash {
        Hash::of(b"[]")
    }

    /// The row as an [`Event`], upcast.
    ///
    /// # Errors
    ///
    /// [`LogError::TooNew`] or [`LogError::BadPayload`].
    pub fn event(&self) -> Result<Event> {
        let seq = to_i64(self.seq.get())?;
        Ok(Event {
            seq: self.seq,
            ts: self.ts,
            kind: decode(seq, &self.kind, self.v, &self.payload)?,
            source: Source::new(self.source.clone()),
            step_id: self.step_id,
        })
    }

    /// The blob this row's payload refers to, if any.
    ///
    /// # Errors
    ///
    /// As [`Row::event`].
    pub fn blob(&self) -> Result<Option<Hash>> {
        Ok(blob_ref(&self.event()?.kind).cloned())
    }
}

impl Store {
    /// Rows after `after`, in seq order, until their payloads pass
    /// `max_bytes`: at least one row when there is one.
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn rows(&self, after: Seq, max_bytes: u64) -> Result<Vec<Row>> {
        let mut stmt =
            self.conn.prepare_cached(&format!("{SELECT} WHERE seq > ?1 ORDER BY seq LIMIT 256"))?;
        let mut out: Vec<Row> = Vec::new();
        let (mut lo, mut bytes) = (to_i64(after.get())?, 0u64);
        loop {
            let rows = stmt.query_map([lo], decode_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
            let Some(last) = rows.last() else { return Ok(out) };
            lo = to_i64(last.seq.get())?;
            for row in rows {
                bytes = bytes.saturating_add(row.payload.len() as u64);
                if bytes > max_bytes && !out.is_empty() {
                    return Ok(out);
                }
                out.push(row);
            }
        }
    }

    /// The row at `seq`, if any.
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn row(&self, seq: Seq) -> Result<Option<Row>> {
        row_on(&self.conn, seq)
    }

    /// The last seq; 0 for an empty log.
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn last_seq(&self) -> Result<Seq> {
        let max: i64 =
            self.conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;
        Ok(seq_of(max))
    }

    /// The restore this DB came from, while no event came after it: the
    /// first start after `daffy-restore` (`agentd/replication.md`).
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn restored(&self) -> Result<Option<Restored>> {
        let epoch = self.agent()?.epoch;
        let row: Option<(i64, i64, i64)> = self
            .conn
            .query_row(
                "SELECT epoch, replicated_seq, agent_seq FROM restores
                 ORDER BY rowid DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((e, replicated, agent)) = row else { return Ok(None) };
        let fresh = u64::try_from(e).ok() == Some(epoch) && self.last_seq()? == seq_of(replicated);
        Ok(fresh.then(|| Restored {
            epoch,
            replicated_seq: seq_of(replicated),
            agent_seq: seq_of(agent),
        }))
    }
}

impl Tx<'_> {
    /// Inserts `row` as it is, with its own seq and ts, and runs every
    /// projection on it. Only a replica writes rows this way: agentd
    /// appends with [`Tx::append`].
    ///
    /// # Errors
    ///
    /// An undecodable payload; SQLite failures (a seq that exists).
    pub fn insert_row(&mut self, row: &Row) -> Result<()> {
        let event = row.event()?;
        let step_id = row.step_id.map(|s| to_i64(s.get())).transpose()?;
        self.db().execute(
            "INSERT INTO events (seq, ts, kind, v, source, step_id, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                to_i64(row.seq.get())?,
                row.ts.as_millis(),
                row.kind,
                row.v,
                row.source,
                step_id,
                row.payload
            ],
        )?;
        for p in self.projections {
            p.apply(self.db(), &event)?;
        }
        Ok(())
    }

    /// Replaces the payload of event `seq` (a purge). Call
    /// [`Tx::rebuild_projections`] after the last rewrite.
    ///
    /// # Errors
    ///
    /// [`LogError::Storage`] when no event has `seq` or the payload does not
    /// decode as the event's kind; SQLite failures.
    pub fn rewrite(&mut self, seq: Seq, payload: &str) -> Result<()> {
        let at = to_i64(seq.get())?;
        let (kind, v): (String, u32) = self
            .db()
            .query_row("SELECT kind, v FROM events WHERE seq = ?1", [at], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?
            .ok_or_else(|| LogError::Storage { detail: format!("no event {seq} to rewrite") })?;
        decode(at, &kind, v, payload)?;
        self.db().execute("UPDATE events SET payload = ?1 WHERE seq = ?2", params![payload, at])?;
        Ok(())
    }

    /// Drops and rebuilds every projection from the log in this
    /// transaction: after [`Tx::rewrite`], no projection or index holds the
    /// old text.
    ///
    /// # Errors
    ///
    /// SQLite failures, or an event the binary cannot read.
    pub fn rebuild_projections(&mut self) -> Result<()> {
        projection::rebuild(self.db(), self.projections)
    }
}

/// The `events_purged` seqs of `row`, if it is one.
///
/// # Errors
///
/// As [`Row::event`].
pub fn purged_seqs(row: &Row) -> Result<Option<Vec<Seq>>> {
    if row.kind != "events_purged" {
        return Ok(None);
    }
    match row.event()?.kind {
        EventKind::EventsPurged(p) => Ok(Some(p.seqs)),
        _ => Ok(None),
    }
}
