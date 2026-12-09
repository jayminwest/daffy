//! The socket ops of `daffy proc resume` and `daffy proc fork`
//! (`fleetd/procedures.md`, "Run errors", "Fork"): each is
//! `fleet::procedures::{resume, fork}` in one transaction, as the operator,
//! then a wake of the dispatch, which starts the run's next pass.

use daffy_core::control::ErrorBody;
use daffy_core::fleet::Actor;
use daffy_core::fleet::procedures as procs;
use daffy_core::procedure::journal::RunId;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Runs, args};
use crate::Fleet;

#[derive(Deserialize)]
struct ResumeArgs {
    run: u64,
}

#[derive(Deserialize)]
struct ForkArgs {
    run: u64,
    at: u32,
    #[serde(default)]
    version: Option<u64>,
}

impl Runs {
    /// `proc_resume {run}`: `{run}`.
    pub(super) async fn resume_op(&self, v: Value) -> Result<Value, ErrorBody> {
        let a: ResumeArgs = args(v)?;
        let run = resume_run(&self.fleet, a.run, Actor::Operator).await?;
        Ok(json!({ "run": run }))
    }

    /// `proc_fork {run, at, version?}`: `{run, parent_run, fork_at}`.
    pub(super) async fn fork_op(&self, v: Value) -> Result<Value, ErrorBody> {
        let a: ForkArgs = args(v)?;
        let run = fork_run(&self.fleet, a.run, a.at, a.version, Actor::Operator).await?;
        Ok(json!({ "run": run, "parent_run": a.run, "fork_at": a.at }))
    }
}

/// Queues ended `run` again by `actor` (`daffy proc resume`, the
/// dashboard's Resume) and wakes the dispatch.
///
/// # Errors
///
/// `not_found`, `conflict` (not resumable), the trigger's refusals, DB
/// failures.
pub(crate) async fn resume_run(fleet: &Fleet, run: u64, actor: Actor) -> Result<RunId, ErrorBody> {
    let runs = Runs::new(fleet);
    let run = runs.write(move |db| procs::resume(db, RunId(run), &actor)).await?;
    runs.wake();
    Ok(run)
}

/// A fork of ended `run` at call `at` (its `version`, else the
/// parent's) by `actor` (`daffy proc fork`, the dashboard's Fork), and a
/// wake of the dispatch.
///
/// # Errors
///
/// `not_found`, `conflict` (not ended), the fork's and the trigger's
/// refusals, DB failures.
pub(crate) async fn fork_run(
    fleet: &Fleet,
    run: u64,
    at: u32,
    version: Option<u64>,
    actor: Actor,
) -> Result<RunId, ErrorBody> {
    let runs = Runs::new(fleet);
    let run = runs.write(move |db| procs::fork(db, RunId(run), at, version, &actor)).await?;
    runs.wake();
    Ok(run)
}
