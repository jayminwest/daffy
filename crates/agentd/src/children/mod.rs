//! A parent's subsessions (`core/children.md`, "Subsession"): the parent's
//! half of what `agentd subsession` ([`crate::subsession`]) runs. The core
//! holds the rules (`daffy_core::children`); this module holds the files,
//! the units and the git worktrees.
//!
//! - [`Subsessions`]: the data directories under `<data>/sub/`, their
//!   units ([`Units`]), and how one ended ([`Subsessions::outcome`]).
//! - [`tools`]: `spawn_subsession`, `end_child` and `list_children`;
//!   [`spawn`]: `spawn_subagent`.
//! - [`subagent`]: a subagent's data directory `<data>/children/<name>/`,
//!   its unit, its definition in fleetd, and `agentd --parent`.
//! - [`watch`]: the poll that gives each ended subsession its one
//!   `subsession:<step_id>` item, freezes the units while the parent is
//!   paused and pauses its subagents (by `Parent`), and removes a data
//!   directory once fleetd has its log.

mod spawn;
pub(crate) mod subagent;
pub(crate) mod tools;
pub(crate) mod watch;
mod worktree;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use daffy_core::background::{SubUnit, UnitState, Units};
use daffy_core::children::subsession::Summary;
use daffy_core::children::{ChildPath, End, Outcome, SUB_UNIT};
use daffy_core::log::payloads::{InboxItem, SubsessionStarted};
use daffy_core::log::{EventKind, LogError, Store};
use daffy_core::tools::ToolUser;
use daffy_core::{Clock, Seq, SystemClock, Timestamp};
use serde::{Deserialize, Serialize};

use crate::definition::Env;
use crate::machine_auth::MachineSigner;
use crate::machine_auth::cli::MachineArgs;
use crate::startup::DB;
use crate::subsession::{JOB, Job, RESULT};

/// The file that `end_child` writes in a subsession's data directory
/// before it stops the unit: the item is then `ended`, not `lost`.
pub const ENDED: &str = "ended.json";

/// What `end_child` leaves for the poll.
#[derive(Debug, Serialize, Deserialize)]
struct Ended {
    reason: String,
}

/// The subsessions of one parent: under its data directory, run by its
/// units, their tools as its tool user.
#[derive(Debug, Clone)]
pub struct Subsessions {
    data: PathBuf,
    units: Arc<dyn Units>,
    user: ToolUser,
    /// The process's [`Env`]: a subagent's definition is checked with it.
    env: Env,
    /// `--fleetd`: for the units agentd starts itself, and for the check
    /// that fleetd has a log before its directory goes.
    fleetd: Option<String>,
    /// Held from a spawn's cap check to its start: spawns of one turn run
    /// in parallel, and each must count the others' units.
    starting: Arc<Mutex<()>>,
    /// The machine flags passed to subsession units.
    machine: MachineArgs,
    /// Signs fleetd `:8081` calls when `--machine-key` is set.
    signer: Option<MachineSigner>,
}

/// A `subsession_started` of the parent's log, with when it was written.
#[derive(Debug, Clone)]
pub struct Started {
    pub at: Timestamp,
    pub event: SubsessionStarted,
}

impl Subsessions {
    /// The subsessions and subagents of the agent at `data`; their tools
    /// run as `env.tool_user`.
    #[must_use]
    pub fn new(units: Arc<dyn Units>, data: &Path, env: &Env, fleetd: Option<String>) -> Self {
        let env = Env { units: None, ..env.clone() };
        let user = env.tool_user;
        Self {
            data: data.to_owned(),
            units,
            user,
            env,
            fleetd,
            starting: Arc::default(),
            machine: MachineArgs::default(),
            signer: None,
        }
    }

    /// Sets the machine flags for subsession units and the signer for
    /// fleetd `:8081` calls (`fleetd/self-hosted.md`).
    #[must_use]
    pub fn with_machine(mut self, machine: MachineArgs, signer: Option<MachineSigner>) -> Self {
        self.machine = machine;
        self.signer = signer;
        self
    }

    /// The machine signer for fleetd calls, when `--machine-key` is set.
    #[must_use]
    pub fn signer(&self) -> Option<&MachineSigner> {
        self.signer.as_ref()
    }

    /// Held by a spawn from its cap check to its start.
    pub fn starting(&self) -> MutexGuard<'_, ()> {
        self.starting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Who runs the tools of the subsessions, and their `git worktree add`.
    #[must_use]
    pub fn user(&self) -> ToolUser {
        self.user
    }

    /// The data directory of the VM's agent: a subagent's is
    /// `<root>/children/<name>` (`agentd/vm.md`, "Paths").
    fn root(&self) -> &Path {
        match self.data.parent() {
            Some(p) if p.file_name().is_some_and(|n| n == "children") => {
                p.parent().unwrap_or(&self.data)
            }
            _ => &self.data,
        }
    }

    /// `<data>/sub/<step_id>/`: the subsession's data directory.
    #[must_use]
    pub fn dir(&self, step_id: Seq) -> PathBuf {
        self.data.join("sub").join(step_id.to_string())
    }

    /// `--fleetd`, if agentd has one.
    #[must_use]
    pub fn fleetd(&self) -> Option<&str> {
        self.fleetd.as_deref()
    }

    /// Whether the unit `name` runs.
    ///
    /// # Errors
    ///
    /// The units cannot tell.
    pub fn runs(&self, name: &str) -> std::io::Result<bool> {
        Ok(self.units.state(name, self.user)? == UnitState::Running)
    }

    /// The verify check of a spawn: its unit runs, or its job file exists
    /// → it happened. A rerun thus never starts a second unit.
    ///
    /// # Errors
    ///
    /// The units cannot tell.
    pub fn started(&self, step_id: Seq, unit: &str) -> std::io::Result<bool> {
        Ok(self.dir(step_id).join(JOB).exists() || self.runs(unit)?)
    }

    /// Writes the job file of `job` in its data directory, then starts its
    /// unit `unit`.
    ///
    /// # Errors
    ///
    /// The directory, the file or the unit cannot be made.
    pub fn start(&self, unit: &str, job: &Job) -> std::io::Result<()> {
        let dir = self.dir(job.step_id);
        make_dir(&dir)?;
        job.write(&dir)?;
        self.units.start_subsession(&SubUnit {
            name: unit.to_owned(),
            data: dir,
            user: self.user,
            fleetd: self.fleetd.clone(),
            machine_key: self.machine.machine_key.clone(),
            machine_name: self.machine.machine_name.clone(),
        })
    }

    /// `end_child`: leaves `reason` for the poll, then stops the unit.
    ///
    /// # Errors
    ///
    /// The file cannot be written, or the units refuse the stop.
    pub fn end(&self, started: &SubsessionStarted, reason: &str) -> std::io::Result<()> {
        self.end_at(&self.dir(started.step_id), &started.unit, reason)
    }

    /// [`Subsessions::end`] of the data directory `dir` and its unit
    /// `unit`: what ending a subagent does for each of its subsessions too
    /// (`core/children.md`, "Subagent", "End").
    ///
    /// # Errors
    ///
    /// The file cannot be written, or the units refuse the stop.
    fn end_at(&self, dir: &Path, unit: &str, reason: &str) -> std::io::Result<()> {
        make_dir(dir)?;
        let bytes = serde_json::to_vec(&Ended { reason: reason.to_owned() })?;
        crate::subsession::atomic(&dir.join(ENDED), &bytes)?;
        self.units.stop(unit, self.user)
    }

    /// Freezes (paused) or thaws the unit `name`.
    ///
    /// # Errors
    ///
    /// The units refuse.
    pub fn hold(&self, name: &str, frozen: bool) -> std::io::Result<()> {
        self.units.hold(name, self.user, frozen)
    }

    /// How the subsession of `s` ended, once its unit is gone at `now`: its
    /// result file; else `end_child`'s file (`ended`); else `lost`. Steps,
    /// cost and the last step come from its own log, if it has one.
    ///
    /// # Errors
    ///
    /// The line to report: one of those files, or the log, is there and
    /// cannot be read. Its item would be a wrong `lost` (no last step, no
    /// cost), so it waits; the next poll tries again.
    pub fn outcome(&self, s: &Started, now: Timestamp) -> Result<Outcome, String> {
        let id = s.event.step_id;
        let dir = self.dir(id);
        let unread = |what: String| {
            format!(
                "agentd: cannot tell how subsession {id} ended: {what}. Its item waits.\nhint: \
                 fix or restore the file; the next poll gives the item"
            )
        };
        if let Some(outcome) = read::<Outcome>(&dir.join(RESULT)).map_err(unread)? {
            return Ok(outcome);
        }
        let summary = log_of(&dir)
            .and_then(|log| log.map(|l| Summary::of(&l)).transpose())
            .map_err(|e| {
                unread(format!("cannot read the log in {}: {e} ({})", dir.display(), e.code()))
            })?
            .unwrap_or_default();
        let last_step = summary.last_step;
        let end = match read::<Ended>(&dir.join(ENDED)).map_err(unread)? {
            Some(e) => End::Ended { reason: e.reason, last_step },
            None => End::Lost { last_step },
        };
        Ok(Outcome {
            end,
            started_at: s.at,
            ended_at: now,
            steps: summary.steps,
            cost_micros: summary.cost_micros,
            worktree: s.event.worktree.clone(),
            model: s.event.model.0.clone(),
        })
    }

    /// The subsessions that run on the VM, at every depth: the units of
    /// the directories under `<data>/sub/` and `<data>/children/*/sub/`
    /// (A21), as `<step_id>` or `<name>/<step_id>`.
    ///
    /// # Errors
    ///
    /// The units cannot tell, or one of those directories is there and
    /// cannot be read: it may hold a running subsession, so the count
    /// would be short.
    pub fn on_vm(&self) -> std::io::Result<Vec<String>> {
        let root = self.root();
        let mut roots = vec![(None, root.join("sub"))];
        for entry in list(&root.join("children"))? {
            let name = entry.file_name().to_string_lossy().into_owned();
            // A subagent's directory that a clean removes is no subagent.
            let gone = name.starts_with(watch::GONE);
            if !gone && entry.file_type().map_err(|e| at(&entry.path(), &e))?.is_dir() {
                roots.push((Some(name), entry.path().join("sub")));
            }
        }
        let mut out = Vec::new();
        for (name, root) in roots {
            for id in entries(&root)? {
                if self.runs(&sub_unit(name.as_deref(), id))? {
                    out.push(name.as_ref().map_or_else(|| id.to_string(), |n| format!("{n}/{id}")));
                }
            }
        }
        Ok(out)
    }

    /// The step ids of every data directory under `<data>/sub/`.
    ///
    /// # Errors
    ///
    /// `<data>/sub/` is there and cannot be read.
    pub fn with_dirs(&self) -> std::io::Result<Vec<Seq>> {
        entries(&self.data.join("sub"))
    }
}

/// The entries of `dir`; none when it is not there.
///
/// # Errors
///
/// `dir` is there and cannot be read; the error names it.
fn list(dir: &Path) -> std::io::Result<Vec<std::fs::DirEntry>> {
    match std::fs::read_dir(dir) {
        Ok(list) => list.map(|e| e.map_err(|e| at(dir, &e))).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(at(dir, &e)),
    }
}

/// The numbered entries of `dir`, in order; none when it is not there.
///
/// # Errors
///
/// `dir` is there and cannot be read; the error names it.
fn entries(dir: &Path) -> std::io::Result<Vec<Seq>> {
    let mut ids: Vec<Seq> =
        list(dir)?.iter().filter_map(|e| e.file_name().to_str()?.parse().ok().map(Seq)).collect();
    ids.sort_unstable();
    Ok(ids)
}

/// The unit of the subsession `id` of subagent `name`, or of the agent
/// itself (`core/children.md`, "Subsession"): `daffy-sub-<name>-<step_id>`,
/// or `daffy-sub-<step_id>`.
fn sub_unit(name: Option<&str>, id: Seq) -> String {
    match name {
        Some(n) => format!("{SUB_UNIT}{n}-{id}"),
        None => format!("{SUB_UNIT}{id}"),
    }
}

/// `e`, its text prefixed with `path`.
fn at(path: &Path, e: &std::io::Error) -> std::io::Error {
    std::io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

/// Makes `dir` (`0700`: `agentd/vm.md`, "Paths").
fn make_dir(dir: &Path) -> std::io::Result<()> {
    make_dir_mode(dir, 0o700)
}

/// Makes `dir` and its missing parents with `mode`. The umask (`0077` in
/// the unit) would take the group's bits from `mode`, so `dir` gets
/// `mode` set after the make.
fn make_dir_mode(dir: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    std::fs::DirBuilder::new().recursive(true).mode(mode).create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode))
}

/// The JSON file at `path`; `None` only when it is not there. Its
/// writers rename it into place, so one that is there is whole.
///
/// # Errors
///
/// It is there and cannot be read or parsed; the error names it.
fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| format!("cannot parse {}: {e}", path.display()))
}

/// The log of the child in `dir`, opened for reads; `None` only when it
/// has none (no `agent.db`). A log that is there but does not open
/// (permissions, corruption, a lock, IO) is an error, never "none":
/// [`watch::Watch::clean`] then keeps the directory.
///
/// # Errors
///
/// The log is there and does not open.
pub(crate) fn log_of(dir: &Path) -> Result<Option<Store>, LogError> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    match Store::open(&dir.join(DB), clock) {
        Ok(log) => Ok(Some(log)),
        Err(LogError::NotFound { .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The summary of the subsession's log in `dir`; `None` when it has none
/// or it does not open (the clean reports that one, and keeps it).
pub(crate) fn summary(dir: &Path) -> Option<Summary> {
    Summary::of(&log_of(dir).ok()??).ok()
}

/// Every `subsession_started` of `store`, in seq order, by step id.
///
/// # Errors
///
/// Log failures.
pub fn started(store: &Store) -> Result<BTreeMap<Seq, Started>, LogError> {
    let mut stmt = store
        .db()
        .prepare_cached("SELECT seq FROM events WHERE kind = 'subsession_started' ORDER BY seq")?;
    let seqs: Vec<i64> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    drop(stmt);
    let mut out = BTreeMap::new();
    for seq in seqs {
        let seq = Seq(u64::try_from(seq).unwrap_or(0));
        for e in store.read(seq..=seq)? {
            if let EventKind::SubsessionStarted(event) = e.kind {
                out.entry(event.step_id).or_insert(Started { at: e.ts, event });
            }
        }
    }
    Ok(out)
}

/// Every `subsession:<step_id>` item of `store`, by step id.
///
/// # Errors
///
/// Log failures.
pub fn items(store: &Store) -> Result<BTreeMap<Seq, InboxItem>, LogError> {
    let mut stmt = store.db().prepare_cached(
        "SELECT seq FROM events WHERE kind = 'inbox_received'
         AND json_extract(payload, '$.source') LIKE 'subsession:%' ORDER BY seq",
    )?;
    let seqs: Vec<i64> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    drop(stmt);
    let mut out = BTreeMap::new();
    for seq in seqs {
        let seq = Seq(u64::try_from(seq).unwrap_or(0));
        for e in store.read(seq..=seq)? {
            if let EventKind::InboxReceived(item) = e.kind
                && let Some(id) = item.source.detail().and_then(|d| d.parse().ok())
            {
                out.entry(Seq(id)).or_insert(item);
            }
        }
    }
    Ok(out)
}

/// Whether `db` has the `subsession_started` of spawn step `step_id`.
///
/// # Errors
///
/// Log failures.
pub fn has_started(db: &rusqlite::Connection, step_id: Seq) -> Result<bool, LogError> {
    let id = i64::try_from(step_id.get()).unwrap_or(i64::MAX);
    let mut stmt = db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM events WHERE kind = 'subsession_started'
         AND json_extract(payload, '$.step_id') = ?1)",
    )?;
    Ok(stmt.query_row([id], |r| r.get(0))?)
}

/// Whether step `step_id` has its `step_completed`: a spawn still in
/// flight has a `subsession_started` and maybe no unit yet.
///
/// # Errors
///
/// Log failures.
pub fn completed(store: &Store, step_id: Seq) -> Result<bool, LogError> {
    let id = i64::try_from(step_id.get()).unwrap_or(i64::MAX);
    let mut stmt = store.db().prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM events WHERE kind = 'step_completed' AND step_id = ?1)",
    )?;
    Ok(stmt.query_row([id], |r| r.get(0))?)
}

/// The path of the subsession of spawn step `step_id` of the log named
/// `parent` (its `agent.name`).
///
/// # Errors
///
/// A name that is not a path, or a parent that is a subsession.
pub fn path_of(parent: &str, step_id: Seq) -> Result<ChildPath, String> {
    ChildPath::parse(parent).and_then(|p| p.subsession(step_id)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
