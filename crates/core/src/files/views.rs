//! The agent's side of the files page (`fleetd/dashboard.md`, "Files"):
//! from its replica, the last view of each file in its current context
//! (`agentd/files.md`, "Tracked files": every view at or after the head),
//! and the paths of the running definition's workdir and `state.md`.
//! [`mark`] compares a view with the file now.

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension as _};

use crate::definition::Definition;
use crate::log::payloads::{FileHash, StepOutput, ToolOutput};
use crate::log::{EventKind, LogError, read_on};
use crate::tools::FileView;
use crate::{Hash, Seq};

/// What the page knows of the agent's files without asking its VM.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Context {
    /// The last view of each path in the context, by path.
    pub views: BTreeMap<String, FileView>,
    /// The seq of the `step_completed` that holds each of those views.
    pub seen: BTreeMap<String, Seq>,
    /// `tools.workdir` of the running definition, as written (`~` kept).
    pub workdir: Option<String>,
    /// Its `state.path`, under `workdir` when relative (`~` kept).
    pub state: Option<String>,
}

/// The view of a file the page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// The file is as the agent last saw it.
    Current,
    /// It changed since.
    Stale,
}

impl Mark {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Stale => "stale",
        }
    }
}

/// Whether the file of `view` is now as the view saw it: by content when
/// both have a sha256, else by size and mtime, as the tracker's check
/// (`agentd/files.md`, `check`).
#[must_use]
pub fn mark(view: &FileView, size: u64, mtime: i64, sha256: Option<&Hash>) -> Mark {
    let same = match (&view.hash, sha256) {
        (FileHash::Content(seen), Some(now)) => seen == now,
        _ => view.size == size && view.mtime == mtime,
    };
    if same { Mark::Current } else { Mark::Stale }
}

/// The [`Context`] of the replica at `path`, read-only (its writer is the
/// replication feature). No replica: an empty one.
///
/// # Errors
///
/// SQLite failures; an event this binary cannot read.
pub fn context(path: &Path) -> Result<Context, LogError> {
    if !path.exists() {
        return Ok(Context::default());
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(path, flags)?;
    let (mut views, mut seen) = (BTreeMap::new(), BTreeMap::new());
    for event in read_on(&db, head(&db)?, i64::MAX)? {
        if let EventKind::StepCompleted(c) = event.kind
            && let StepOutput::Tool(ToolOutput { view: Some(view), .. }) = c.output
        {
            let path = view.path.to_string_lossy().into_owned();
            seen.insert(path.clone(), event.seq);
            views.insert(path, view);
        }
    }
    let text: Option<Option<String>> = db
        .query_row(
            "SELECT json_extract(payload, '$.text') FROM events
             WHERE kind = 'definition_loaded' ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let def = text.flatten().and_then(|t| crate::definition::parse(&t).ok());
    let workdir = def.as_ref().map(|d| shown(&d.tools.workdir));
    Ok(Context { views, seen, workdir, state: def.as_ref().map(state_path) })
}

/// `d`'s `state.path`, under its `tools.workdir` when relative (`~` kept).
#[must_use]
pub fn state_path(d: &Definition) -> String {
    if d.state.path.starts_with("~") {
        shown(&d.state.path)
    } else {
        shown(&d.tools.workdir.join(&d.state.path))
    }
}

/// The seq of the head: `new_head` of the last `compaction_completed`, or
/// 0 (every event is in the context).
fn head(db: &Connection) -> Result<i64, LogError> {
    let last: Option<i64> = db
        .query_row(
            "SELECT seq FROM events WHERE kind = 'compaction_completed' ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(seq) = last else { return Ok(0) };
    match read_on(db, seq, seq)?.pop().map(|e| e.kind) {
        Some(EventKind::CompactionCompleted(c)) => Ok(i64::try_from(c.new_head.get()).unwrap_or(0)),
        _ => Ok(0),
    }
}

fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
