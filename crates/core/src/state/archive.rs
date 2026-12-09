//! The archive (`core/state.md`, "archive"): items that compaction moves out
//! of `state.md`. Each item is one `archive_added` event; [`Archive`] is the
//! `archive` projection. Append-only: an item that is no longer true stays.

use rusqlite::{Connection, params};

use crate::Seq;
use crate::log::payloads::ArchiveAdded;
use crate::log::{Event, EventKind, NewEvent, Projection, Result, Source, Tx};

/// The projection's table.
pub const TABLE: &str = "archive";

/// The `archive` projection: one row per `archive_added` event.
#[derive(Debug, Clone, Copy)]
pub struct Archive;

impl Projection for Archive {
    fn name(&self) -> &'static str {
        TABLE
    }

    fn version(&self) -> u32 {
        1
    }

    fn tables(&self) -> &'static [&'static str] {
        &[TABLE]
    }

    fn schema(&self) -> &'static str {
        "CREATE TABLE archive (
           item_seq    INTEGER PRIMARY KEY REFERENCES events(seq),
           about       INTEGER,
           added_at    INTEGER NOT NULL
         );
         CREATE INDEX archive_about ON archive (about)"
    }

    fn apply(&self, db: &Connection, event: &Event) -> Result<()> {
        let EventKind::ArchiveAdded(a) = &event.kind else { return Ok(()) };
        let seq = i64::try_from(event.seq.get()).unwrap_or(i64::MAX);
        db.execute(
            "INSERT INTO archive (item_seq, about, added_at) VALUES (?1, ?2, ?3)",
            params![seq, a.about.map(crate::Timestamp::as_millis), event.ts.as_millis()],
        )?;
        Ok(())
    }
}

/// Appends one archive item in `tx`, with `source` (the compaction's
/// `compaction:<started>`). Only compaction calls it, in the transaction of
/// its `compaction_completed`, before that event (`core/state.md`
/// invariant 4, `core/compaction.md` invariant 7). Returns its seq.
///
/// # Errors
///
/// Log failures.
pub fn add(tx: &mut Tx<'_>, item: ArchiveAdded, source: Source) -> Result<Seq> {
    tx.append(NewEvent::new(EventKind::ArchiveAdded(item)).source(source))
}
