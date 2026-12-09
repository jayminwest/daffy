//! Blobs (`core/log.md`, "Blobs", rules 3, 4 and 6; invariants 10 and 11):
//! large tool output lives in the `blobs` table while an event at or after
//! the head refers to it.
//!
//! Write path: [`Tx::output_body`] in the transaction of the `step_completed`
//! that holds the body. Read path: [`Store::get_blob`]. Delete path:
//! [`Tx::gc_blobs`] in the transaction of `compaction_completed`.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, params};

use super::payloads::{OutputBody, StepOutput};
use super::{EventKind, LogError, Result, Store, Tx, UpcastError, upcast};
use crate::units::Size;
use crate::{Hash, Seq};

/// The kinds whose payload can refer to a blob. [`blob_ref`] reads them.
const BLOB_KINDS: &str = "'step_completed','subsession_seeded'";

/// The blob an event refers to, if any. The one place that knows which
/// payloads hold a blob ref.
pub(super) fn blob_ref(kind: &EventKind) -> Option<&Hash> {
    match kind {
        EventKind::StepCompleted(c) => match &c.output {
            StepOutput::Tool(t) => match &t.body {
                OutputBody::Blob { blob, .. } | OutputBody::Image { image: blob, .. } => Some(blob),
                OutputBody::Text { .. } => None,
            },
            StepOutput::Model(_) | StepOutput::Failed { .. } => None,
        },
        EventKind::SubsessionSeeded(s) => Some(&s.prefix),
        _ => None,
    }
}

/// Decodes one stored payload, as [`Store::read`] does.
pub(super) fn decode(seq: i64, kind: &str, v: u32, payload: &str) -> Result<EventKind> {
    upcast(kind, v, payload).map_err(|e| match e {
        UpcastError::Unknown { kind, v } => LogError::TooNew { unknown: vec![(kind, v)] },
        decode @ UpcastError::Decode { .. } => {
            LogError::BadPayload { seq: u64::try_from(seq).unwrap_or(0), source: decode }
        }
    })
}

fn seq_param(seq: Seq) -> Result<i64> {
    i64::try_from(seq.get())
        .map_err(|_| LogError::Storage { detail: format!("seq {seq} is out of range") })
}

/// Every blob that an event at or after `head` refers to, with the first
/// event that refers to it.
fn refs(db: &Connection, head: Seq) -> Result<Vec<(Hash, i64)>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT seq, kind, v, payload FROM events
         WHERE seq >= ?1 AND kind IN ({BLOB_KINDS}) ORDER BY seq"
    ))?;
    let rows = stmt.query_map([seq_param(head)?], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get(2)?, r.get::<_, String>(3)?))
    })?;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for row in rows {
        let (seq, kind, v, payload) = row?;
        if let Some(hash) = blob_ref(&decode(seq, &kind, v, &payload)?)
            && seen.insert(hash.clone())
        {
            out.push((hash.clone(), seq));
        }
    }
    Ok(out)
}

/// The head of the log in `db` ([`Store::head`]).
fn head_of(db: &Connection) -> Result<Seq> {
    let last: Option<(i64, u32, String)> = db
        .query_row(
            "SELECT seq, v, payload FROM events WHERE kind = 'compaction_completed'
             ORDER BY seq DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((seq, v, payload)) = last else { return seeded(db) };
    match decode(seq, "compaction_completed", v, &payload)? {
        EventKind::CompactionCompleted(c) => Ok(c.new_head),
        other => {
            Err(LogError::Storage { detail: format!("event {seq} decoded as {}", other.name()) })
        }
    }
}

/// A log with no `compaction_completed`: the seq of its `subsession_seeded`
/// (a subsession before its first compaction, rule 8), else 0.
fn seeded(db: &Connection) -> Result<Seq> {
    let seq: Option<i64> = db
        .query_row(
            "SELECT seq FROM events WHERE kind = 'subsession_seeded' ORDER BY seq LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(Seq(seq.map_or(0, |s| u64::try_from(s).unwrap_or(0))))
}

fn put(db: &Connection, bytes: &[u8]) -> Result<Hash> {
    let hash = Hash::of(bytes);
    let size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
    db.execute(
        "INSERT OR IGNORE INTO blobs (hash, size, bytes) VALUES (?1, ?2, ?3)",
        params![hash.as_str(), size, bytes],
    )?;
    Ok(hash)
}

impl Tx<'_> {
    /// Stores `bytes` as a blob if no blob has them yet (rule 4). Call it in
    /// the transaction of the `step_completed` that refers to it (invariant 11).
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn put_blob(&self, bytes: &[u8]) -> Result<Hash> {
        put(self.db(), bytes)
    }

    /// The body of a tool output with an image (rule 9): `text` in the event,
    /// the image's bytes in `blobs`, raw, whatever their size.
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn image_body(&self, text: String, image: &crate::tools::Image) -> Result<OutputBody> {
        let size = u64::try_from(image.bytes.len()).unwrap_or(u64::MAX);
        Ok(OutputBody::Image {
            text,
            image: self.put_blob(&image.bytes)?,
            media_type: image.media_type.clone(),
            size,
        })
    }

    /// The body of a tool output whose text is `text`, the capped text the
    /// model sees (rule 2): a blob ref if `text` is over `threshold`
    /// (`limits.blob_threshold`, rule 3), else the text itself.
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn output_body(&self, text: String, threshold: Size) -> Result<OutputBody> {
        let size = u64::try_from(text.len()).unwrap_or(u64::MAX);
        if size <= threshold.bytes() {
            return Ok(OutputBody::Text { text });
        }
        Ok(OutputBody::Blob { blob: self.put_blob(text.as_bytes())?, size })
    }

    /// Rule 6: deletes each blob that no event at or after `head` refers to.
    /// Call it in the transaction of `compaction_completed`, with its
    /// `new_head`. Returns how many blobs it deleted.
    ///
    /// # Errors
    ///
    /// [`LogError::TooNew`] or [`LogError::BadPayload`] for an event it
    /// cannot read; SQLite failures. Nothing is deleted then.
    pub fn gc_blobs(&self, head: Seq) -> Result<usize> {
        let keep: BTreeSet<String> =
            refs(self.db(), head)?.into_iter().map(|(h, _)| h.as_str().to_owned()).collect();
        let all: Vec<String> = {
            let mut stmt = self.db().prepare_cached("SELECT hash FROM blobs")?;
            stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        let mut deleted = 0;
        for hash in all.iter().filter(|h| !keep.contains(*h)) {
            deleted += self.db().execute("DELETE FROM blobs WHERE hash = ?1", [hash])?;
        }
        Ok(deleted)
    }

    /// [`Tx::gc_blobs`] at the head of the log as this transaction sees
    /// it: the replica's rule 6, when a push brings a compaction.
    ///
    /// # Errors
    ///
    /// As [`Tx::gc_blobs`].
    pub fn gc_blobs_at_head(&self) -> Result<usize> {
        self.gc_blobs(head_of(self.db())?)
    }
}

impl Store {
    /// The bytes of the blob `hash`, if it exists. Used by context to render
    /// the tail.
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn get_blob(&self, hash: &Hash) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn()
            .query_row("SELECT bytes FROM blobs WHERE hash = ?1", [hash.as_str()], |r| r.get(0))
            .optional()?)
    }

    /// The head: `new_head` of the last `compaction_completed`. A log with
    /// none: the seq of its `subsession_seeded` (a subsession's head until
    /// its first compaction, `core/context.md`), else seq 0 (every event is
    /// in the tail).
    ///
    /// # Errors
    ///
    /// [`LogError::TooNew`] or [`LogError::BadPayload`] when that event
    /// cannot be read; SQLite failures.
    pub fn head(&self) -> Result<Seq> {
        head_of(self.conn())
    }

    /// Whether a blob that an event at or after `head` refers to holds
    /// `needle`. Only the tail has blobs (rule 6), so a purge needs to look
    /// in none: this tells [`Store::in_tail`] that the text is the model's.
    ///
    /// # Errors
    ///
    /// [`LogError::TooNew`] or [`LogError::BadPayload`] for an event it
    /// cannot read; SQLite failures.
    pub(super) fn tail_blob_holds(&self, head: Seq, needle: &str) -> Result<bool> {
        for (hash, _) in refs(self.conn(), head)? {
            let bytes = self.get_blob(&hash)?.unwrap_or_default();
            if String::from_utf8_lossy(&bytes).contains(needle) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Invariant 10: every blob that an event at or after the head refers to
    /// exists, and its hash is the sha256 of its bytes. Part of
    /// [`Store::check_integrity`].
    pub(super) fn check_blobs(&self) -> Result<()> {
        for (hash, seq) in refs(self.conn(), self.head()?)? {
            match self.get_blob(&hash)? {
                None => {
                    return Err(LogError::Corrupt {
                        detail: format!("blob {hash} that event {seq} refers to is missing"),
                    });
                }
                Some(bytes) if Hash::of(&bytes) != hash => {
                    return Err(LogError::Corrupt {
                        detail: format!("blob {hash} that event {seq} refers to has other bytes"),
                    });
                }
                Some(_) => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "blobs_tests.rs"]
mod tests;
