//! The `files` projection (`agentd/files.md`, "Tracked files"): one row per
//! tracked path. Invariant 5: it is a function of the log alone. A view in a
//! tool step's `step_completed` sets a row; `file_changed` and
//! `state_changed` update it; `compaction_completed` drops the rows whose
//! last view is before the new head (`state.path` keeps its row).

use std::path::{Path, PathBuf};

use daffy_core::Seq;
use daffy_core::log::payloads::{FileHash, FileView, StepOutput, ToolOutput};
use daffy_core::log::{Event, EventKind, LogError, Projection, Result};
use rusqlite::{Connection, OptionalExtension as _, Row as SqlRow, params};

/// The table's name.
pub(super) const TABLE: &str = "files";

/// One row of `files`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Row {
    pub path: PathBuf,
    /// `None` if the file is gone, or `state.path` has no row yet.
    pub hash: Option<FileHash>,
    pub size: Option<u64>,
    /// Unix ns.
    pub mtime: Option<i64>,
    /// The `step_completed` of the last view; `None` for `state.path` with no view.
    pub view_seq: Option<Seq>,
    /// The last `file_changed` or `state_changed`, if later than the view.
    pub change_seq: Option<Seq>,
}

impl Row {
    /// `state.path` before the log has any of its content.
    pub(super) fn unknown(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            hash: None,
            size: None,
            mtime: None,
            view_seq: None,
            change_seq: None,
        }
    }

    fn decode(r: &SqlRow<'_>) -> rusqlite::Result<(String, Option<String>, Self)> {
        let seq =
            |i| r.get::<_, Option<i64>>(i).map(|s| s.and_then(|s| u64::try_from(s).ok()).map(Seq));
        let path: String = r.get(0)?;
        let row = Self {
            path: PathBuf::from(&path),
            hash: None,
            size: r.get::<_, Option<i64>>(2)?.and_then(|s| u64::try_from(s).ok()),
            mtime: r.get(3)?,
            view_seq: seq(4)?,
            change_seq: seq(5)?,
        };
        Ok((path, r.get(1)?, row))
    }
}

const SELECT: &str = "SELECT path, hash, size, mtime, view_seq, change_seq FROM files";

fn finish((path, hash, mut row): (String, Option<String>, Row)) -> Result<Row> {
    row.hash = hash
        .map(|h| h.parse::<FileHash>())
        .transpose()
        .map_err(|e| LogError::Storage { detail: format!("files row {path}: {e}") })?;
    Ok(row)
}

/// Every tracked row, by path.
pub(super) fn rows(db: &Connection) -> Result<Vec<Row>> {
    let mut stmt = db.prepare_cached(&format!("{SELECT} ORDER BY path"))?;
    let raw = stmt.query_map([], Row::decode)?.collect::<rusqlite::Result<Vec<_>>>()?;
    raw.into_iter().map(finish).collect()
}

/// The row of `path`, if it is tracked.
pub(super) fn row(db: &Connection, path: &Path) -> Result<Option<Row>> {
    let mut stmt = db.prepare_cached(&format!("{SELECT} WHERE path = ?1"))?;
    stmt.query_row([text(path)], Row::decode).optional()?.map(finish).transpose()
}

/// The `files` table as a [`Projection`]. It knows `state.path`, because a
/// `state_changed` event names no path.
#[derive(Debug, Clone)]
pub struct FilesTable {
    state_path: PathBuf,
}

impl FilesTable {
    /// The projection for an agent whose `state.path` is `state_path`
    /// (absolute, symlinks resolved).
    #[must_use]
    pub fn new(state_path: PathBuf) -> Self {
        Self { state_path }
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn int(seq: Seq) -> i64 {
    i64::try_from(seq.get()).unwrap_or(i64::MAX)
}

pub(super) fn view_of(event: &Event) -> Option<&FileView> {
    let EventKind::StepCompleted(c) = &event.kind else { return None };
    let StepOutput::Tool(ToolOutput { view, .. }) = &c.output else { return None };
    view.as_ref()
}

/// Sets the content of `path` after a change event at `seq`.
fn changed(
    db: &Connection,
    path: &Path,
    hash: Option<&FileHash>,
    size: Option<u64>,
    mtime: Option<i64>,
    seq: Seq,
) -> Result<()> {
    let size = size.map(|s| i64::try_from(s).unwrap_or(i64::MAX));
    db.execute(
        "INSERT INTO files (path, hash, size, mtime, view_seq, change_seq)
         VALUES (?1, ?2, ?3, ?4, NULL, ?5)
         ON CONFLICT (path) DO UPDATE SET hash = excluded.hash, size = excluded.size,
           mtime = excluded.mtime, change_seq = excluded.change_seq",
        params![text(path), hash.map(ToString::to_string), size, mtime, int(seq)],
    )?;
    Ok(())
}

impl Projection for FilesTable {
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
        "CREATE TABLE files (
           path       TEXT    PRIMARY KEY,
           hash       TEXT,
           size       INTEGER,
           mtime      INTEGER,
           view_seq   INTEGER REFERENCES events(seq),
           change_seq INTEGER REFERENCES events(seq)
         )"
    }

    fn apply(&self, db: &Connection, event: &Event) -> Result<()> {
        if let Some(v) = view_of(event) {
            db.execute(
                "INSERT INTO files (path, hash, size, mtime, view_seq, change_seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL)
                 ON CONFLICT (path) DO UPDATE SET hash = excluded.hash, size = excluded.size,
                   mtime = excluded.mtime, view_seq = excluded.view_seq, change_seq = NULL",
                params![
                    text(&v.path),
                    v.hash.to_string(),
                    i64::try_from(v.size).unwrap_or(i64::MAX),
                    v.mtime,
                    int(event.seq)
                ],
            )?;
            return Ok(());
        }
        match &event.kind {
            EventKind::FileChanged(f) => {
                changed(db, &f.path, f.new_hash.as_ref(), f.size, f.mtime, event.seq)
            }
            // The event has no size or mtime: the next check hashes state.md.
            EventKind::StateChanged(s) => {
                let hash = FileHash::Content(s.hash.clone());
                changed(db, &self.state_path, Some(&hash), None, None, event.seq)
            }
            EventKind::CompactionCompleted(c) => {
                let (state, head) = (text(&self.state_path), int(c.new_head));
                db.execute(
                    "DELETE FROM files WHERE path != ?1 AND (view_seq IS NULL OR view_seq < ?2)",
                    params![state, head],
                )?;
                db.execute(
                    "UPDATE files SET view_seq = NULL WHERE path = ?1 AND view_seq < ?2",
                    params![state, head],
                )?;
                Ok(())
            }
            _ => Ok(()),
        }
    }
}
