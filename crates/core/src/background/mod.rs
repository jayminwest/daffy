//! Background jobs (`core/step.md`, "Backgrounded tools"): a tool call that
//! the model asks to run in the background. The step's effect is "start the
//! job", not the job: the job runs as a transient systemd unit named
//! `daffy-bg-<step_id>`, and a wrapper writes its output and then its exit
//! code to `<output>/<step_id>/`: `<data>/bg/` without a tool user, a
//! directory that only root can write with one (`agentd/vm.md`, "Paths"). When the job ends, its result enters the
//! inbox as one `tool:<step_id>` item.
//!
//! - [`Units`] hides the service manager: start a unit, ask if it runs,
//!   freeze, thaw and stop it. agentd gives `systemd-run` and `systemctl`;
//!   tests give [`FakeUnits`]. The core starts no unit itself. agentd's
//!   subsessions run on it too (`core/children.md`).
//! - [`Jobs`]: the paths of a job, its start (for `bash`), its verify check
//!   and its result.
//! - [`JobsTable`]: the `background_jobs` projection, a built-in of every
//!   store: each start step, and whether its result item arrived.
//!   [`running`] lists the jobs that started and have no item.
//! - [`Watch`]: one look at every running job (`poll`): the result items of
//!   the jobs that ended, and a freeze or thaw so that the jobs are frozen
//!   exactly while the agent is paused. agentd's watcher and startup step 11
//!   both call it, so a job that ends while agentd is down and one that ends
//!   while it runs take the same path.

mod fake;
mod table;
mod units;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::UNIX_EPOCH;

use serde_json::json;

use crate::definition;
use crate::log::payloads::InboxItem;
use crate::log::{Source, Store};
use crate::tools::{ToolUser, tool_env};
use crate::{Seq, Timestamp};

pub use fake::FakeUnits;
pub use table::{Job, JobsTable, TABLE, running};
pub use units::{MainEnd, Outcome, SubUnit, Unit, UnitState, Units};

/// The body of a job's item when its unit is gone with no record and it
/// wrote no exit code (a VM restart).
pub const INTERRUPTED: &str = "interrupted: outcome unknown";

/// The body of a job's item when it wrote no exit code and its unit
/// failed with `outcome` (`core/step.md`): a kill by `MemoryMax` names
/// the limit.
#[must_use]
pub fn failed_text(outcome: &Outcome) -> String {
    if outcome.result == "oom-kill" {
        return "killed: out of memory (tools.background.memory_max)".to_owned();
    }
    let mut text = format!("ended with no exit code: systemd result {}", outcome.result);
    let _ = match outcome.main {
        Some(MainEnd::Signal(n)) => write!(text, ", signal {n}"),
        Some(MainEnd::Exited(n)) => write!(text, ", status {n}"),
        None => Ok(()),
    };
    text
}

/// The text of a background start step.
#[must_use]
pub fn started_text(step_id: Seq) -> String {
    format!("started in background as {step_id}")
}

/// The unit name of the job of `step_id`. It holds the `step_id`, so a
/// rerun of the start step cannot start a second job.
#[must_use]
pub fn unit_name(step_id: Seq) -> String {
    format!("daffy-bg-{step_id}")
}

/// The name of the job file in `<data>/bg/<step_id>/`.
pub const JOB_FILE: &str = "job";

/// The background jobs of one agent: the units, `<data>/bg/` and the
/// output directory.
#[derive(Debug, Clone)]
pub struct Jobs {
    units: Arc<dyn Units>,
    dir: PathBuf,
    output: PathBuf,
    user: ToolUser,
}

impl Jobs {
    /// The jobs under the data directory `data`, run as `user` by `units`.
    /// Their output and exit codes go under `output`: `<data>/bg` when
    /// `None`.
    #[must_use]
    pub fn new(units: Arc<dyn Units>, data: &Path, output: Option<&Path>, user: ToolUser) -> Self {
        let dir = data.join("bg");
        let output = output.map_or_else(|| dir.clone(), Path::to_owned);
        Self { units, dir, output, user }
    }

    /// `<data>/bg/<step_id>/`: agentd's files of the job.
    #[must_use]
    pub fn dir(&self, step_id: Seq) -> PathBuf {
        self.dir.join(step_id.to_string())
    }

    /// `<output>/<step_id>/`: the unit's files.
    #[must_use]
    pub fn output_dir(&self, step_id: Seq) -> PathBuf {
        self.output.join(step_id.to_string())
    }

    /// `<output>/<step_id>/output`.
    #[must_use]
    pub fn output_path(&self, step_id: Seq) -> PathBuf {
        self.output_dir(step_id).join("output")
    }

    /// `<output>/<step_id>/exit_code`.
    #[must_use]
    pub fn exit_code_path(&self, step_id: Seq) -> PathBuf {
        self.output_dir(step_id).join("exit_code")
    }

    /// Starts the job of `step_id`: makes its directory, then its unit.
    /// The output directory is the unit's to make (with a tool user, root
    /// makes it); without one it is the same directory. A start that fails
    /// removes the job's files, unless its unit runs: no item will ever
    /// come for the job, so the watch would never remove them. A crash
    /// before the removal leaves the step open, and its rerun starts again.
    ///
    /// # Errors
    ///
    /// The directory or the unit cannot be made.
    pub fn start(
        &self,
        step_id: Seq,
        command: &str,
        workdir: &Path,
        limits: &definition::Background,
    ) -> std::io::Result<()> {
        std::fs::create_dir_all(self.dir(step_id))?;
        let started = self.start_unit(step_id, command, workdir, limits);
        if started.is_err() && !matches!(self.started(step_id), Ok(true)) {
            // The start's error is the one to give; a removal that fails
            // leaves files, as before.
            let _ = self.discard(step_id);
        }
        started
    }

    fn start_unit(
        &self,
        step_id: Seq,
        command: &str,
        workdir: &Path,
        limits: &definition::Background,
    ) -> std::io::Result<()> {
        self.units.start(&Unit {
            name: unit_name(step_id),
            command: command.to_owned(),
            workdir: workdir.to_owned(),
            env: tool_env::of_job(),
            user: self.user,
            job: self.dir(step_id).join(JOB_FILE),
            output: self.output_path(step_id),
            exit_code: self.exit_code_path(step_id),
            limits: limits.clone(),
        })
    }

    /// The verify check of a start step: its unit runs or failed, or its
    /// exit-code file exists → the job started.
    ///
    /// # Errors
    ///
    /// The units cannot tell.
    pub fn started(&self, step_id: Seq) -> std::io::Result<bool> {
        if self.exit_code_path(step_id).exists() {
            return Ok(true);
        }
        let name = unit_name(step_id);
        Ok(self.units.state(&name, self.user)? == UnitState::Running
            || self.units.outcome(&name, self.user)?.is_some())
    }

    /// The exit code the wrapper wrote, once it wrote all of it.
    fn exit_code(&self, step_id: Seq) -> Option<i32> {
        let text = std::fs::read_to_string(self.exit_code_path(step_id)).ok()?;
        text.strip_suffix('\n')?.trim().parse().ok()
    }

    /// The result item of `job` if it ended; `None` while it runs. An exit
    /// code is checked before and after the unit, so a job that ends
    /// between the two checks is not taken for an interrupted one. With no
    /// exit code, the unit's failure says how it ended, if it has one.
    ///
    /// # Errors
    ///
    /// The units cannot tell whether the job runs.
    pub fn ended(&self, job: &Job, now: Timestamp) -> std::io::Result<Option<InboxItem>> {
        let id = job.step_id;
        let code = match self.exit_code(id) {
            Some(code) => Some(code),
            None if self.units.state(&unit_name(id), self.user)? == UnitState::Running => {
                return Ok(None);
            }
            None => self.exit_code(id),
        };
        let ended_at = match code {
            Some(_) => self.modified(id).unwrap_or(now),
            None => now,
        };
        let body = match code {
            Some(code) => {
                let bytes = std::fs::read(self.output_path(id)).unwrap_or_default();
                let mut text = String::from_utf8_lossy(&bytes).into_owned();
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                let _ = write!(text, "exit {code}");
                text
            }
            None => match self.units.outcome(&unit_name(id), self.user)? {
                Some(outcome) => failed_text(&outcome),
                None => INTERRUPTED.to_owned(),
            },
        };
        let source = format!("tool:{id}");
        Ok(Some(InboxItem {
            source: Source::new(source.clone()),
            sender: None,
            sent_at: ended_at,
            dedupe_key: source,
            body,
            meta: json!({
                "step_id": id.get(),
                "unit": unit_name(id),
                "exit_code": code,
                "started_at": job.started_at.0,
                "ended_at": ended_at.0,
            }),
            ambient: false,
        }))
    }

    /// When the wrapper wrote the exit code.
    fn modified(&self, step_id: Seq) -> Option<Timestamp> {
        let at = std::fs::metadata(self.exit_code_path(step_id)).ok()?.modified().ok()?;
        let ms = at.duration_since(UNIX_EPOCH).ok()?.as_millis();
        Some(Timestamp(i64::try_from(ms).ok()?))
    }

    fn hold(&self, step_id: Seq, frozen: bool) -> std::io::Result<()> {
        self.units.hold(&unit_name(step_id), self.user, frozen)
    }

    /// Removes the files of the job of `step_id`: its output directory,
    /// then its job directory. Only for a job whose item is in the log (or
    /// that never started and has no unit: [`Jobs::start`], [`Watch::poll`]): the
    /// item holds the output, and an exit code that is gone before the item
    /// is in the log would make the job look interrupted. Nothing there is
    /// a success.
    ///
    /// # Errors
    ///
    /// A directory stays.
    pub fn discard(&self, step_id: Seq) -> std::io::Result<()> {
        let fail = |path: PathBuf| {
            move |e: std::io::Error| {
                std::io::Error::new(e.kind(), format!("{}: {e}", path.display()))
            }
        };
        let output = self.output_dir(step_id);
        if self.output != self.dir && output.exists() {
            self.units.discard(&unit_name(step_id), self.user).map_err(fail(output))?;
        }
        let dir = self.dir(step_id);
        match std::fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(fail(dir)(e)),
            _ => Ok(()),
        }
    }

    /// The step ids of every job that has files: the numbered entries of
    /// `<data>/bg/` and of the output directory.
    fn with_files(&self) -> BTreeSet<Seq> {
        [&self.dir, &self.output]
            .into_iter()
            .filter_map(|d| std::fs::read_dir(d).ok())
            .flatten()
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok().map(Seq))
            .collect()
    }
}

/// What one [`Watch::poll`] found.
#[derive(Debug, Default)]
pub struct Polled {
    /// The result items of the jobs that ended, for `Inbox::receive`.
    pub items: Vec<InboxItem>,
    /// One line per failed check, freeze or thaw, for agentd's stderr: only
    /// the lines of a job that differ from its last poll's, so a call that
    /// keeps failing the same way is one line, not one per poll.
    pub errors: Vec<String>,
}

/// agentd's watch over the running jobs. It holds only the hold state it
/// last set on each job; every other fact is in the log.
#[derive(Debug)]
pub struct Watch {
    jobs: Jobs,
    /// `true`: frozen. A job not in it has an unknown state (a new job, any
    /// job after a restart, or a hold that failed), so the next poll sets it.
    held: BTreeMap<Seq, bool>,
    /// The error lines of each job at its last poll. A job with none (or
    /// whose calls work again) is not in it.
    reported: BTreeMap<Seq, Vec<String>>,
    /// The jobs whose item a poll gave and whose files stay until the item
    /// is in the log. `None` until the first poll, which adds every job
    /// with files (a crash can leave them between the item and the
    /// removal, and a start step that `recover()` poisoned or interrupted
    /// leaves the files its first attempts made).
    ended: Option<BTreeSet<Seq>>,
}

impl Watch {
    #[must_use]
    pub fn new(jobs: Jobs) -> Self {
        Self { jobs, held: BTreeMap::new(), reported: BTreeMap::new(), ended: None }
    }

    /// One look at every running job of `store` (the writer, locked once
    /// for one read): the result items of the jobs that ended, and a freeze
    /// (paused) or thaw (not paused) of each job whose hold differs, and
    /// the removal of the files of each job whose item is now in the log,
    /// or whose start step completed without `Ok` and that has no unit: no
    /// item will come for it. The unit calls run without the lock.
    ///
    /// # Errors
    ///
    /// Log failures. A failed unit call is a line in [`Polled::errors`].
    pub fn poll(&mut self, store: &Mutex<Store>, now: Timestamp) -> crate::log::Result<Polled> {
        // Taken for the poll; a poll that fails leaves `None`, and the next
        // one looks at every job with files again.
        let mut ended = self.ended.take().unwrap_or_else(|| self.jobs.with_files());
        let (jobs, paused, logged, not_started) = {
            let store = store.lock().unwrap_or_else(PoisonError::into_inner);
            let logged = table::ended(&store, &ended)?;
            let not_started = table::not_started(&store, &ended)?;
            (running(&store)?, crate::control::paused(&store)?.is_some(), logged, not_started)
        };
        let mut polled = Polled::default();
        for id in not_started {
            ended.remove(&id);
            // A unit that runs although its step says no job keeps its
            // files; one the manager cannot tell about is tried again at
            // the next start.
            match self.jobs.started(id) {
                Ok(false) => self.discard(id, &mut polled),
                Ok(true) => {}
                Err(e) => polled
                    .errors
                    .push(format!("agentd: cannot check background job {}: {e}", unit_name(id))),
            }
        }
        for id in logged {
            ended.remove(&id);
            self.discard(id, &mut polled);
        }
        self.held.retain(|id, _| jobs.iter().any(|j| j.step_id == *id));
        self.reported.retain(|id, _| jobs.iter().any(|j| j.step_id == *id));
        for job in &jobs {
            let mut errors = Vec::new();
            if let Some(item) = self.look(job, paused, now, &mut errors) {
                self.held.remove(&job.step_id);
                ended.insert(job.step_id);
                polled.items.push(item);
            }
            if errors.is_empty() {
                self.reported.remove(&job.step_id);
            } else if self.reported.get(&job.step_id) != Some(&errors) {
                polled.errors.extend(errors.iter().cloned());
                self.reported.insert(job.step_id, errors);
            }
        }
        self.ended = Some(ended);
        Ok(polled)
    }

    /// Removes the files of the job of `step_id`. A failure is one line;
    /// the next start's first poll tries again.
    fn discard(&self, step_id: Seq, polled: &mut Polled) {
        if let Err(e) = self.jobs.discard(step_id) {
            polled.errors.push(format!(
                "agentd: cannot remove the files of background job {}: {e}",
                unit_name(step_id)
            ));
        }
    }

    /// One look at `job`: its item if it ended, else its hold set. Each
    /// failed call is a line in `errors`.
    fn look(
        &mut self,
        job: &Job,
        paused: bool,
        now: Timestamp,
        errors: &mut Vec<String>,
    ) -> Option<InboxItem> {
        match self.jobs.ended(job, now) {
            Ok(Some(item)) => return Some(item),
            Ok(None) => {}
            Err(e) => errors.push(format!(
                "agentd: cannot check background job {}: {e}",
                unit_name(job.step_id)
            )),
        }
        if self.held.get(&job.step_id) == Some(&paused) {
            return None;
        }
        // Only a hold that took is kept: a failed one is tried again.
        match self.jobs.hold(job.step_id, paused) {
            Ok(()) => {
                self.held.insert(job.step_id, paused);
            }
            Err(e) => {
                self.held.remove(&job.step_id);
                let what = if paused { "freeze" } else { "thaw" };
                errors.push(format!(
                    "agentd: cannot {what} background job {}: {e}",
                    unit_name(job.step_id)
                ));
            }
        }
        None
    }
}
