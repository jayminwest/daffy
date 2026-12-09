//! `state.md` versions (`core/state.md`, M0 part). The log keeps every
//! content of `state.md` as a `state_changed` event. This module is the one
//! place that knows how a version's text is stored:
//!
//! - [`changed`] builds the event for a new content. It leaves `text` out
//!   when an earlier version has the same hash, so a return to an earlier
//!   content stores no second copy.
//! - [`text`] gives the text of any version, wherever it is stored.
//! - [`Versions`] is the `state_versions` projection. Every [`Store`] has it
//!   (a built-in projection), so [`changed`] always finds earlier versions.
//! - [`init`] (`agentd init`) records the first version; [`restore`]
//!   (startup, "Files") writes the last version back to a missing file.
//!   Both touch the file as the tool user, who owns it (`agentd/vm.md`).
//!
//! The file tracker (`agentd/files.md`) detects the changes and appends the
//! events.
//!
//! The archive (M2): [`Archive`] is the `archive` projection (built in);
//! compaction appends items with [`archive::add`]. Search (M2):
//! [`search::search`] runs a [`SearchQuery`]; the `search` tool is
//! [`add_tool`] over a [`Recall`].
//!
//! [`Store`]: crate::log::Store

use std::path::Path;

use rusqlite::{Connection, OptionalExtension as _, params};

use crate::log::payloads::{ChangeCause, StateChanged};
use crate::log::{self, Event, EventKind, LogError, NewEvent, Projection, Result, Tx};
use crate::tools::{ToolError, ToolUser};
use crate::{Hash, Seq};

pub mod archive;
pub mod search;
mod tool;

pub use archive::Archive;
pub use search::{Label, SearchHit, SearchQuery};
pub use tool::{Recall, SearchTool, StoreRecall, add_tool};

/// The projection's table.
pub const TABLE: &str = "state_versions";

/// The `state_versions` projection: one row per `state_changed` event.
#[derive(Debug, Clone, Copy)]
pub struct Versions;

fn int(seq: Seq) -> i64 {
    i64::try_from(seq.get()).unwrap_or(i64::MAX)
}

fn seq(n: i64) -> Seq {
    Seq(u64::try_from(n).unwrap_or(0))
}

/// The first version with `hash`, and its size.
fn first_with(db: &Connection, hash: &Hash) -> Result<Option<(Seq, i64)>> {
    let mut stmt = db.prepare_cached(
        "SELECT version_seq, size FROM state_versions WHERE hash = ?1
         ORDER BY version_seq LIMIT 1",
    )?;
    Ok(stmt.query_row([hash.to_string()], |r| Ok((seq(r.get(0)?), r.get(1)?))).optional()?)
}

impl Projection for Versions {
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
        "CREATE TABLE state_versions (
           version_seq  INTEGER PRIMARY KEY REFERENCES events(seq),
           step_id      INTEGER REFERENCES events(seq),
           hash         TEXT    NOT NULL,
           size         INTEGER NOT NULL,
           cause        TEXT    NOT NULL CHECK (cause IN ('step','external'))
         );
         CREATE INDEX state_versions_hash ON state_versions (hash, version_seq)"
    }

    fn apply(&self, db: &Connection, event: &Event) -> Result<()> {
        let EventKind::StateChanged(s) = &event.kind else { return Ok(()) };
        let size = match &s.text {
            Some(text) => i64::try_from(text.len()).unwrap_or(i64::MAX),
            None => {
                first_with(db, &s.hash)?.map(|(_, size)| size).ok_or_else(|| LogError::Storage {
                    detail: format!(
                        "state_changed {} has no text and no earlier version has {}",
                        event.seq, s.hash
                    ),
                })?
            }
        };
        let (cause, step_id) = match s.cause {
            ChangeCause::Step => ("step", event.step_id.map(int)),
            ChangeCause::External => ("external", None),
        };
        db.execute(
            "INSERT INTO state_versions (version_seq, step_id, hash, size, cause)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![int(event.seq), step_id, s.hash.to_string(), size, cause],
        )?;
        Ok(())
    }
}

/// The `state_changed` payload for a content with `hash` and `text`, read
/// on `db` (a [`Tx::db`], so versions appended earlier in the same
/// transaction count). `text` is left out if an earlier version has `hash`.
///
/// `hash` is the hash of the file's bytes; `text` is those bytes as UTF-8
/// (lossy). The caller passes both because it already hashed the bytes.
///
/// # Errors
///
/// SQLite failures.
pub fn changed(
    db: &Connection,
    hash: Hash,
    text: String,
    cause: ChangeCause,
) -> Result<StateChanged> {
    let text = if first_with(db, &hash)?.is_some() { None } else { Some(text) };
    Ok(StateChanged { hash, text, cause })
}

/// The last version, if `state.md` has any.
///
/// # Errors
///
/// SQLite failures.
pub fn last(db: &Connection) -> Result<Option<Seq>> {
    let n: Option<i64> =
        db.query_row("SELECT MAX(version_seq) FROM state_versions", [], |r| r.get(0))?;
    Ok(n.map(seq))
}

/// The size in bytes of the last version at or before `at`: what
/// `state.md` held at that point of the log. `None` before the first version.
///
/// # Errors
///
/// SQLite failures.
pub fn size_at(db: &Connection, at: Seq) -> Result<Option<u64>> {
    let n: Option<i64> = db
        .query_row(
            "SELECT size FROM state_versions WHERE version_seq <= ?1
             ORDER BY version_seq DESC LIMIT 1",
            params![int(at)],
            |r| r.get(0),
        )
        .optional()?;
    Ok(n.map(|n| u64::try_from(n).unwrap_or(0)))
}

/// The text of the version at `version` (`core/state.md`, `text(version)`):
/// its own `text`, or else the `text` of the first version with its hash.
///
/// # Errors
///
/// [`LogError::Storage`] when `version` is not a `state_changed` event;
/// SQLite failures.
pub fn text(db: &Connection, version: Seq) -> Result<String> {
    let not_a_version =
        || LogError::Storage { detail: format!("event {version} is not a state_changed event") };
    let state = |seq: Seq| -> Result<StateChanged> {
        let event = log::read_on(db, int(seq), int(seq))?.pop();
        match event.map(|e| e.kind) {
            Some(EventKind::StateChanged(s)) => Ok(s),
            _ => Err(not_a_version()),
        }
    };
    let s = state(version)?;
    if let Some(text) = s.text {
        return Ok(text);
    }
    let (first, _) = first_with(db, &s.hash)?.ok_or_else(not_a_version)?;
    state(first)?.text.ok_or_else(|| LogError::Storage {
        detail: format!("the first version with {} ({first}) has no text", s.hash),
    })
}

/// `agentd init`: if `path` exists, its content is the first version; else
/// writes an empty file there. Either way appends
/// `state_changed{cause: External}` in `tx`, with no `system` item. Returns
/// its seq.
///
/// The file belongs to the tool user (`agentd/vm.md`, "Users"): `user`
/// reads it or makes it, so a new file is the tool user's.
///
/// # Errors
///
/// [`LogError::Storage`] when `path` cannot be read or written, or `user`
/// cannot be entered (the detail names the path); log failures.
pub fn init(tx: &mut Tx<'_>, path: &Path, user: ToolUser) -> Result<Seq> {
    let bytes = user.read_or_create(path).map_err(|e| storage(path, e))?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let event = changed(tx.db(), Hash::of(&bytes), text, ChangeCause::External)?;
    tx.append(NewEvent::new(EventKind::StateChanged(event)))
}

/// Startup step "Files": if nothing is at `path`, writes the last version's
/// text there. Appends nothing. Returns whether it wrote the file. With no
/// version in the log there is nothing to restore.
///
/// `user`, the tool user that owns the file, checks the path and writes it.
/// The write goes to a temporary file in the same directory, then renames
/// it, so a kill never leaves a part of the text at `path`.
///
/// # Errors
///
/// [`LogError::Storage`] when `path` cannot be written, or `user` cannot be
/// entered (the detail names the path); log failures.
pub fn restore(db: &Connection, path: &Path, user: ToolUser) -> Result<bool> {
    let Some(version) = last(db)? else { return Ok(false) };
    let text = text(db, version)?;
    let name = path.file_name().map_or_else(|| "state.md".into(), |n| n.to_string_lossy());
    let tmp = path.with_file_name(format!(".{name}.restore"));
    user.create_if_absent(path, &tmp, text).map_err(|e| storage(path, e))
}

/// A subagent's first `state.md` (`core/children.md`, "Subagent"): its
/// parent writes `text` at `path` as the tool user, who owns the file,
/// unless a file is there already (a rerun of the spawn). Returns whether
/// it wrote the file.
///
/// # Errors
///
/// [`LogError::Storage`] when `path` cannot be written, or `user` cannot be
/// entered (the detail names the path).
pub fn seed(path: &Path, text: &str, user: ToolUser) -> Result<bool> {
    let name = path.file_name().map_or_else(|| "state.md".into(), |n| n.to_string_lossy());
    let tmp = path.with_file_name(format!(".{name}.seed"));
    user.create_if_absent(path, &tmp, text.to_owned()).map_err(|e| storage(path, e))
}

/// A tool user's file IO failure as a log error. `io` texts name the path
/// already; a failure to enter the user gets it added.
fn storage(path: &Path, e: ToolError) -> LogError {
    let shown = path.display().to_string();
    let detail = if e.0.contains(&shown) { e.0 } else { format!("{shown}: {}", e.0) };
    LogError::Storage { detail }
}

#[cfg(test)]
mod search_tests;
#[cfg(test)]
mod tests;
