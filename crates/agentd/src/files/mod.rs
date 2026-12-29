//! The file tracker (`agentd/files.md`): the one place that knows which files
//! the model has seen in its context, and `state.md`.
//!
//! - [`Tracker`] implements the core's [`Files`] trait: `view`, `header`,
//!   `guard` (for `read`, `write`, `edit`) and `observe` (for the step runner).
//! - [`Tracker::check`] runs at each step boundary; [`Tracker::check_startup`]
//!   at startup step "Files" (it restores a missing `state.md` first).
//! - [`FilesTable`] is the `files` projection. Register it with
//!   `Store::add_projection(tracker.projection())`.
//!
//! `observe` and `check` run in the writer task, on the writer's transaction.
//! `guard` runs in a tool's task, so it reads the log through its own
//! connection (`agentd/loop.md`, "Writer": readers use their own connections).

mod disk;
mod table;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use daffy_core::definition::{Definition, RequireView};
use daffy_core::log::payloads::{ChangeCause, FileChanged, FileHash, StepKind};
use daffy_core::log::{self, EventKind, NewEvent, Projection, StepLink, Store, Tx};
use daffy_core::state;
use daffy_core::timefmt::{self, Zone, ZoneError};
use daffy_core::tools::{FileView, Files, Seen, ToolUser};
use daffy_core::{Clock, Hash, Seq, Timestamp};

pub use table::FilesTable;

use table::Row;

/// The tracker's settings (`agentd/files.md`, "Config").
#[derive(Debug, Clone)]
pub struct Config {
    /// `state.path`, absolute, symlinks resolved.
    pub state_path: PathBuf,
    /// `files.require_view`: which refusals `write` and `edit` get.
    pub require_view: RequireView,
    /// `files.git`: add `GitInfo` to views.
    pub git: bool,
    /// `files.max_hash_bytes`: larger files are tracked by size and mtime.
    pub max_hash_bytes: u64,
    /// The definition's `timezone`, for the times the model sees.
    pub zone: Zone,
    /// agentd's `--tool-user`: it owns `state.md` and restores it.
    pub tool_user: ToolUser,
}

impl Config {
    /// The settings of `def`. `state_path` is `state.path` as startup
    /// resolved it; its directory's symlinks are resolved here. `tool_user`
    /// is agentd's `--tool-user`.
    ///
    /// # Errors
    ///
    /// [`ZoneError`] when the time zone database has no `def.timezone`.
    pub fn new(
        def: &Definition,
        state_path: &Path,
        tool_user: ToolUser,
    ) -> Result<Self, ZoneError> {
        Ok(Self {
            state_path: resolved(state_path),
            require_view: def.files.require_view,
            git: def.files.git,
            max_hash_bytes: def.files.max_hash_bytes.bytes(),
            zone: Zone::named(&def.timezone)?,
            tool_user,
        })
    }
}

/// `path` with the symlinks of its directory resolved; the file itself may
/// not exist yet.
fn resolved(path: &Path) -> PathBuf {
    if let Ok(p) = path.canonicalize() {
        return p;
    }
    match (path.parent().and_then(|d| d.canonicalize().ok()), path.file_name()) {
        (Some(dir), Some(name)) => dir.join(name),
        _ => path.to_owned(),
    }
}

/// The file tracker of one agent.
pub struct Tracker {
    config: Config,
    clock: Arc<dyn Clock>,
    /// A read handle on the DB for `guard`. Never written through.
    reader: Mutex<Store>,
}

/// A tracked file whose content differs from its row.
struct Change {
    path: PathBuf,
    old: Option<FileHash>,
    new: Option<Seen>,
    /// `state.path` only: the new text (empty if the file is gone).
    state_text: Option<String>,
}

impl Tracker {
    /// A tracker for the agent DB at `db`, with its own read connection.
    ///
    /// # Errors
    ///
    /// As [`Store::open`].
    pub fn open(config: Config, db: &Path, clock: Arc<dyn Clock>) -> log::Result<Self> {
        let reader = Store::open(db, clock.clone())?;
        Ok(Self { config, clock, reader: Mutex::new(reader) })
    }

    /// The `files` projection for this agent's `state.path`.
    #[must_use]
    pub fn projection(&self) -> Box<dyn Projection> {
        Box::new(FilesTable::new(self.config.state_path.clone()))
    }

    /// Startup step "Files" (`agentd/startup.md`): if `state.md` is missing,
    /// `state::restore` writes the last version back as the tool user; then
    /// [`Tracker::check`].
    /// After it, the file's hash equals the last version's hash
    /// (`core/state.md`, invariant 3).
    ///
    /// # Errors
    ///
    /// A log failure, or `state.md` cannot be written; `tx` then writes nothing.
    pub fn check_startup(&self, tx: &mut Tx<'_>) -> log::Result<Vec<PathBuf>> {
        state::restore(tx.db(), &self.config.state_path, self.config.tool_user)?;
        self.check(tx)
    }

    /// Called at each step boundary before `next()`: appends
    /// `file_changed{External}` (or `state_changed{External}`) for each
    /// tracked file whose content changed outside every step, and one
    /// `system` item that lists them all, in `tx`. Returns the changed paths.
    ///
    /// # Errors
    ///
    /// A log failure; `tx` then writes nothing.
    pub fn check(&self, tx: &mut Tx<'_>) -> log::Result<Vec<PathBuf>> {
        let changes = self.changes(tx.db())?;
        let (mut first, mut parts, mut paths) = (None, Vec::new(), Vec::new());
        for change in changes {
            let at = change
                .new
                .as_ref()
                .map_or(tx.now(), |s| Timestamp(s.stat.mtime.div_euclid(1_000_000)));
            parts.push(format!(
                "{} ({})",
                change.path.display(),
                timefmt::absolute(at, &self.config.zone)
            ));
            paths.push(change.path.clone());
            let kind = event(tx.db(), change, ChangeCause::External)?;
            let seq = tx.append(NewEvent::new(kind))?;
            first.get_or_insert(seq);
        }
        if let Some(first) = first {
            tx.receive_system(first, format!("changed outside your steps: {}", parts.join(", ")))?;
        }
        Ok(paths)
    }

    /// [`Tracker::check`] at a step boundary, in a write transaction of
    /// `store` only when a first look finds a change: a boundary with none
    /// opens no transaction (daffy-4f8a23). The transaction looks again.
    ///
    /// # Errors
    ///
    /// As [`Tracker::check`].
    pub fn check_store(&self, store: &mut Store) -> log::Result<Vec<PathBuf>> {
        if self.changes(store.db()).is_ok_and(|c| c.is_empty()) {
            return Ok(Vec::new());
        }
        store.transaction(|tx| self.check(tx))
    }

    /// Every tracked file whose `size` or `mtime` differs from its row and
    /// whose hash then differs too. One `stat` per path, all in one request
    /// as the tool user; a hash (one request each) only on a changed
    /// `stat`. A request that cannot run finds no change: the next check
    /// looks again.
    fn changes(&self, db: &rusqlite::Connection) -> log::Result<Vec<Change>> {
        let (state, user) = (&self.config.state_path, self.config.tool_user);
        let mut rows = table::rows(db)?;
        if !rows.iter().any(|r| &r.path == state) {
            rows.push(Row::unknown(state));
        }
        let paths: Vec<PathBuf> = rows.iter().map(|r| r.path.clone()).collect();
        let Ok(now) = user.stats(&paths) else { return Ok(Vec::new()) };
        let mut out = Vec::new();
        for (row, now) in rows.into_iter().zip(now) {
            let same = match (&row.hash, now) {
                (Some(_), Some(st)) => row.size == Some(st.size) && row.mtime == Some(st.mtime),
                (None, None) => true,
                _ => false,
            };
            if same {
                continue;
            }
            if &row.path == state {
                // Any new content is a version; a gone file is an empty one.
                let Ok(file) = user.bytes(&row.path) else { continue };
                let (bytes, stat) = file.map_or((Vec::new(), None), |(b, s)| (b, Some(s)));
                let hash = FileHash::Content(Hash::of(&bytes));
                if row.hash.as_ref() == Some(&hash) {
                    continue;
                }
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let new = stat.map(|stat| Seen { hash, stat });
                out.push(Change { path: row.path, old: row.hash, new, state_text: Some(text) });
                continue;
            }
            let new = user.seen(&row.path, self.config.max_hash_bytes).ok().map(|(_, s)| s);
            if new.as_ref().map(|s| &s.hash) == row.hash.as_ref() {
                continue;
            }
            out.push(Change { path: row.path, old: row.hash, new, state_text: None });
        }
        Ok(out)
    }

    /// `<by>` of the guard text: the step that made the change at
    /// `change_seq`, or `outside your steps`.
    fn by(reader: &Store, change_seq: Option<Seq>) -> log::Result<String> {
        let outside = || Ok("outside your steps".to_owned());
        let Some(seq) = change_seq else { return outside() };
        let Some(change) = reader.read(seq..=seq)?.pop() else { return outside() };
        let cause = match &change.kind {
            EventKind::FileChanged(f) => f.cause,
            EventKind::StateChanged(s) => s.cause,
            _ => return outside(),
        };
        let (ChangeCause::Step, Some(step_id)) = (cause, change.step_id) else { return outside() };
        let tool = match reader.read(step_id..=step_id)?.pop().map(|e| e.kind) {
            Some(EventKind::StepStarted(s)) => match s.kind {
                StepKind::Tool { name, .. } => name,
                StepKind::Model => "model".into(),
            },
            _ => "unknown".into(),
        };
        Ok(format!("by step {step_id} ({tool})"))
    }

    /// The guard after the path exists and its view is required.
    /// `allow_unread` (`files.require_view = "stale"`): a file with no view at
    /// or after the head passes, and only a changed file is refused.
    fn guard_existing(
        &self,
        path: &Path,
        now: &Seen,
        allow_unread: bool,
    ) -> log::Result<Result<(), String>> {
        let reader = self.reader.lock().unwrap_or_else(PoisonError::into_inner);
        let row = table::row(reader.db(), path)?;
        let Some((row, view_seq)) = row.and_then(|r| r.view_seq.map(|v| (r, v))) else {
            if allow_unread {
                return Ok(Ok(()));
            }
            return Ok(Err(format!(
                "you have not read {} in this context. Read it, then try again.",
                path.display()
            )));
        };
        let view = reader.read(view_seq..=view_seq)?.pop();
        let last = view.as_ref().and_then(|e| table::view_of(e).map(|v| (v.hash.clone(), e.ts)));
        let Some((hash, read_at)) = last else {
            return Err(log::LogError::Storage {
                detail: format!(
                    "files row {} names view {view_seq}, which has no view",
                    path.display()
                ),
            });
        };
        if hash == now.hash {
            return Ok(Ok(()));
        }
        let by = Self::by(&reader, row.change_seq)?;
        Ok(Err(format!(
            "{} changed since you last read it at {} ({by}). Read it again, then try again.",
            path.display(),
            timefmt::absolute(read_at, &self.config.zone)
        )))
    }
}

/// The event that records `change` with `cause`; `db` is the transaction's,
/// for the earlier versions of `state.md`.
fn event(db: &rusqlite::Connection, change: Change, cause: ChangeCause) -> log::Result<EventKind> {
    if let Some(text) = change.state_text {
        let hash = match change.new.map(|s| s.hash) {
            Some(FileHash::Content(h)) => h,
            _ => Hash::of(text.as_bytes()),
        };
        return Ok(EventKind::StateChanged(state::changed(db, hash, text, cause)?));
    }
    let new = change.new;
    Ok(EventKind::FileChanged(FileChanged {
        path: change.path,
        old_hash: change.old,
        new_hash: new.as_ref().map(|s| s.hash.clone()),
        size: new.as_ref().map(|s| s.stat.size),
        mtime: new.as_ref().map(|s| s.stat.mtime),
        cause,
    }))
}

impl Files for Tracker {
    fn view(&self, path: &Path, _step_id: Seq) -> Result<FileView, String> {
        let (path, seen) = self.config.tool_user.seen(path, self.config.max_hash_bytes)?;
        let git = if self.config.git { disk::git(&path, self.config.tool_user) } else { None };
        Ok(FileView { path, hash: seen.hash, size: seen.stat.size, mtime: seen.stat.mtime, git })
    }

    /// `<path> · modified <time> (<relative>) · git <commit> (dirty)`. The
    /// relative time is to now, which is the `ts` of the step's
    /// `step_completed` up to the step runner's commit.
    fn header(&self, view: &FileView) -> String {
        let modified = Timestamp(view.mtime.div_euclid(1_000_000));
        let mut line = format!(
            "{} · modified {}",
            view.path.display(),
            timefmt::both(modified, self.clock.now(), &self.config.zone)
        );
        if let Some(git) = &view.git {
            line.push_str(" · git ");
            line.push_str(git.commit.get(..7).unwrap_or(&git.commit));
            if git.dirty {
                line.push_str(" (dirty)");
            }
        }
        line
    }

    fn guard(&self, path: &Path, content: Option<&[u8]>) -> Result<(), String> {
        if self.config.require_view == RequireView::Off {
            return Ok(());
        }
        // A file that does not exist needs no view. A path that is not a
        // regular file is the tool's error to give.
        let Ok((path, now)) = self.config.tool_user.seen(path, self.config.max_hash_bytes) else {
            return Ok(());
        };
        // A rerun of a `write` after a crash: its content is already there.
        if content.is_some_and(|c| FileHash::Content(Hash::of(c)) == now.hash) {
            return Ok(());
        }
        let allow_unread = self.config.require_view == RequireView::Stale;
        self.guard_existing(&path, &now, allow_unread).unwrap_or_else(|e| {
            Err(format!("cannot check your last view of {}: {e}. Try again.", path.display()))
        })
    }

    fn observe(&self, tx: &mut Tx<'_>, step_id: Seq, view: Option<&FileView>) -> log::Result<()> {
        for change in self.changes(tx.db())? {
            let viewed = view.is_some_and(|v| v.path == change.path);
            if viewed && change.state_text.is_none() {
                continue;
            }
            let kind = event(tx.db(), change, ChangeCause::Step)?;
            tx.append(NewEvent::new(kind).step(StepLink::Of(step_id)))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
