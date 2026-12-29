//! `agentd subsession --data <dir>` (`core/children.md`, "Subsession"): a
//! subsession's own log, made from the job file that its parent's start
//! step wrote, and its result file. The loop runs on the log as on an
//! agent's ([`crate::startup`]) and ends at its first `GoIdle`
//! ([`crate::agent`]). A subsession is never resumed (A5): a directory
//! with a log is refused.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use daffy_core::children::subsession::{self, Summary};
use daffy_core::children::{ChildContext, ChildPath, End, Outcome, Seed, Spawn};
use daffy_core::log::{Lock, LogError, Store};
use daffy_core::{Clock, Seq, Timestamp};
use serde::{Deserialize, Serialize};

use crate::definition::{self, Env, Loaded};
use crate::exit::{self, Exit};
use crate::files::{self, Tracker};
use crate::init;
use crate::startup::{DB, LOCK, add_projections};

/// The job file in the data directory: the parent writes it before it
/// starts the unit.
pub const JOB: &str = "job.json";

/// The result file: the subsession writes it at its end, and the parent
/// reads it once the unit is gone.
pub const RESULT: &str = "result.json";

/// The state file of a subsession's definition. A subsession has no
/// `state.md` (`core/context.md`): nothing makes this file.
const STATE: &str = "state.md";

/// What the parent's start step gives its subsession.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    /// The parent's path.
    pub parent: String,
    /// The spawn step: the subsession's id.
    pub step_id: Seq,
    pub task: String,
    pub context: ChildContext,
    /// The parent's definition text at the start step.
    pub definition: String,
    /// Its `tools.enabled` (`children::tools_for`).
    pub tools: Vec<String>,
    /// Its worktree, its `tools.workdir`; `None`: the parent's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// Its first request (`children::seed`).
    pub seed: Seed,
    /// The parent's environment, in the format of `tools::tool_env::VAR`:
    /// the unit's, as a background job gets a foreground `bash`'s. The
    /// root helper reads only this field (`agentd/vm.md`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub env: String,
}

impl Job {
    /// Writes the job file in `dir`, whole or not at all.
    ///
    /// # Errors
    ///
    /// IO failures.
    pub fn write(&self, dir: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        atomic(&dir.join(JOB), &bytes)
    }

    fn read(data: &Path) -> Result<Self, Exit> {
        let path = data.join(JOB);
        let check = "subsession (job)";
        let hint = "the parent agentd writes the job file before it starts the unit";
        let text = fs::read(&path).map_err(|e| {
            Exit::new(exit::NOT_FOUND, check, format!("cannot read {}: {e}", path.display()), hint)
        })?;
        serde_json::from_slice(&text).map_err(|e| {
            Exit::new(exit::INVALID, check, format!("{} is not a job: {e}", path.display()), hint)
        })
    }

    fn spawn(&self) -> Spawn<'_> {
        Spawn {
            parent: &self.parent,
            step_id: self.step_id,
            task: &self.task,
            context: self.context,
            model: &self.seed.model,
            reasoning: self.seed.reasoning,
        }
    }
}

/// A subsession whose log is made: the definition it runs on, and where
/// its end goes.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub loaded: Loaded,
    pub end: Ending,
}

/// Where a subsession's end goes.
#[derive(Debug, Clone)]
pub struct Ending {
    result: PathBuf,
    worktree: Option<String>,
    /// A procedure's agent call: the procedure profile (`core/harness.md`).
    pub(crate) procedure: bool,
}

impl Ending {
    /// The end of a procedure's agent call: its result file, no worktree.
    pub(crate) fn new(result: PathBuf) -> Self {
        Self { result, worktree: None, procedure: true }
    }

    /// Writes the result file of `end` at `ended_at`, with the rest of the
    /// item's `meta` from `store` (`core/children.md`, "Result item").
    ///
    /// # Errors
    ///
    /// Log failures, or the file cannot be written.
    pub(crate) fn write(
        &self,
        store: &Store,
        end: impl FnOnce(&Summary) -> End,
        model: &str,
        ended_at: Timestamp,
    ) -> Result<(), String> {
        let summary = Summary::of(store).map_err(|e| e.to_string())?;
        let started_at = store.agent().map_err(|e| e.to_string())?.created_at;
        let outcome = Outcome {
            end: end(&summary),
            started_at,
            ended_at,
            steps: summary.steps,
            cost_micros: summary.cost_micros,
            worktree: self.worktree.clone(),
            model: model.to_owned(),
        };
        let bytes = serde_json::to_vec(&outcome).map_err(|e| e.to_string())?;
        atomic(&self.result, &bytes)
            .map_err(|e| format!("cannot write {}: {e}", self.result.display()))
    }
}

/// The log of the subsession of `<data>/job.json`: the `agent` row of its
/// path, with its parent, then `subsession_seeded` and its task
/// (`children::subsession::open`), made in whole as `init` makes an
/// agent's ([`init::whole`]): a kill leaves no log or a whole one. The
/// definition runs as the job's, with the subsession's path as its name
/// and a `state.md` that nothing makes.
///
/// # Errors
///
/// Exit 3 when `agent.db` exists (`not resumable`) or there is no job
/// file; 5 when the job or its definition is not valid; the log's exits.
pub fn create(data: &Path, clock: &Arc<dyn Clock>, env: &Env) -> Result<Prepared, Exit> {
    let db = data.join(DB);
    if db.exists() {
        return Err(Exit::new(
            exit::NOT_FOUND,
            "subsession (agent.db)",
            format!("subsession {} is not resumable: {} exists", data.display(), db.display()),
            "spawn it again: a subsession is never resumed (A5)",
        ));
    }
    let job = Job::read(data)?;
    let invalid = |e: String| Exit::new(exit::INVALID, "subsession (job)", e, "fix the parent");
    let path = ChildPath::parse(&job.parent)
        .and_then(|p| p.subsession(job.step_id))
        .map_err(|e| invalid(e.to_string()))?;
    let spawn = job.spawn();
    let text = subsession::definition(&job.definition, &spawn, &job.tools, job.worktree.as_deref())
        .map_err(|e| invalid(daffy_core::definition::render(&e)))?;
    let mut loaded = definition::resolve(&text, env).map_err(|e| invalid(e.join("\n")))?;
    loaded.def.name = path.to_string();
    loaded.def.state.path = data.join(STATE);
    let _lock =
        Lock::acquire(&data.join(LOCK)).map_err(|e| Exit::log("subsession (lock)", &e, data))?;
    let fail = |e| Exit::new(exit::ERROR, "subsession (log)", e, "fix the cause");
    init::whole(&db, fail, |part| make(part, &loaded, &job, clock, env))?;
    let end = Ending { result: data.join(RESULT), worktree: job.worktree, procedure: false };
    Ok(Prepared { loaded, end })
}

/// The DB and its first events, with agentd's projections, as `init`
/// makes an agent's.
fn make(
    db: &Path,
    loaded: &Loaded,
    job: &Job,
    clock: &Arc<dyn Clock>,
    env: &Env,
) -> Result<Seq, Exit> {
    let log =
        |e: LogError| Exit::new(exit::ERROR, "subsession (log)", e.to_string(), "fix the cause");
    let def = &loaded.def;
    let mut store = Store::create_child(db, &def.name, &job.parent, clock.clone()).map_err(log)?;
    let config = files::Config::new(def, &def.state.path, env.tool_user).map_err(|e| {
        Exit::new(exit::INVALID, "subsession (job)", e.to_string(), "fix the parent")
    })?;
    let tracker = Tracker::open(config, db, clock.clone()).map_err(log)?;
    add_projections(&mut store, &tracker);
    store.transaction(|tx| subsession::open(tx, &job.spawn(), &job.seed)).map_err(log)
}

/// Writes `bytes` to `path` through a file next to it and a rename.
pub(crate) fn atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}
