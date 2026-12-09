//! The fleetd side of a procedure run (`fleetd/procedures.md`, "Runner
//! API", "Run lifecycle", "Lost passes"): the runner API on port 8000 for
//! the `Run(run, pass)` caller ([`api`]), the dispatch and the watch of
//! passes ([`watch`]), and the socket ops of `daffy proc run`,
//! `daffy proc cancel`, `daffy proc resume` and `daffy proc fork` ([`redo`]).
//!
//! Every decision is `daffy_core::fleet::procedures` (`queue`, `runner`) in
//! one transaction; this module translates HTTP and the socket, and removes
//! the VMs those transactions free through [`ProcVms`].
//!
//! [`start_run`] is the one entry of every trigger: manual here and on
//! the dashboard (`dashboard::procs`), schedule ([`schedule`], whose
//! table is its own [`schedule::FEATURE`]); events, Slack, the agent tool
//! and the trigger URL call it too.

mod api;
pub(crate) mod budget;
mod redo;

pub(crate) use redo::{fork_run, resume_run};
pub(crate) mod schedule;
mod watch;

use std::sync::Arc;

use daffy_core::control::ErrorBody;
use daffy_core::fleet::procedures::runner::{self, Freed};
use daffy_core::fleet::procedures::{self as procs, ProcedureError, Start, logs};
use daffy_core::fleet::{Actor, FleetDb, Schema};
use daffy_core::procedure::journal::RunId;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::features::procedure_vms::ProcVms;
use crate::fleet::error_body;
use crate::{Feature, Fleet, Parts, blocking, no_recover};

pub const FEATURE: Feature = Feature {
    schema: Schema { feature: "proc_runner", migrations: &[] },
    recover: no_recover,
    mount,
};

/// The runs' console lines (`run_logs`, after the runs); no ops of its own:
/// the runner API writes them, `proc_logs` reads them.
pub const LOGS: Feature =
    Feature { schema: logs::SCHEMA, recover: no_recover, mount: |_| Parts::new() };

fn mount(fleet: &Fleet) -> Parts {
    let runs = Runs::new(fleet);
    let parts = Parts::new()
        .agent(api::routes(runs.clone()))
        .dashboard(crate::features::dashboard::procs::routes(fleet))
        .op("proc_run", {
            let runs = runs.clone();
            move |v| {
                let runs = runs.clone();
                async move { runs.run_op(v).await }
            }
        })
        .op("proc_cancel", {
            let runs = runs.clone();
            move |v| {
                let runs = runs.clone();
                async move { runs.cancel_op(v).await }
            }
        })
        .op("proc_resume", {
            let runs = runs.clone();
            move |v| {
                let runs = runs.clone();
                async move { runs.resume_op(v).await }
            }
        })
        .op("proc_fork", {
            let runs = runs.clone();
            move |v| {
                let runs = runs.clone();
                async move { runs.fork_op(v).await }
            }
        });
    if fleet.settings().proc.enable {
        parts.task(watch::watch(runs.clone())).task(schedule::schedule(runs))
    } else {
        parts
    }
}

/// Wakes the dispatch: a run was queued, or a pass ended.
#[derive(Default)]
struct Wake(Notify);

/// The runs of one fleetd: cheap to clone.
#[derive(Clone)]
pub(crate) struct Runs {
    fleet: Fleet,
    vms: Arc<ProcVms>,
}

/// An answer body of a procedures error.
fn body(e: &ProcedureError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint())
}

#[derive(Deserialize)]
struct RunArgs {
    name: String,
    #[serde(default)]
    args: Option<Value>,
}

#[derive(Deserialize)]
struct CancelArgs {
    run: u64,
    #[serde(default)]
    reason: String,
}

fn args<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, ErrorBody> {
    serde_json::from_value(v).map_err(|e| {
        let hint = Some("see 'daffy proc --help'".into());
        ErrorBody::new("invalid", format!("bad request: {e}"), hint)
    })
}

impl Runs {
    fn new(fleet: &Fleet) -> Self {
        Self { fleet: fleet.clone(), vms: Arc::new(ProcVms::new(fleet)) }
    }

    fn wake(&self) {
        wake(&self.fleet);
    }

    /// `f` on the writer, off the async threads.
    async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut FleetDb) -> Result<T, ProcedureError> + Send + 'static,
    ) -> Result<T, ErrorBody> {
        let fleet = self.fleet.clone();
        blocking(move || {
            let done = fleet.write(|db| Ok(f(db))).map_err(|e| error_body(&e))?;
            done.map_err(|e| body(&e))
        })
        .await
    }

    /// Removes the VM of each pass in `freed`; a failed `rm` is the sweep's.
    async fn free(&self, freed: Vec<Freed>) {
        for f in freed {
            let _ = self.vms.remove_ended(f.run, f.pass, &f.vm).await;
        }
    }

    /// `daffy proc run`: a manual run, as the operator.
    async fn run_op(&self, v: Value) -> Result<Value, ErrorBody> {
        let a: RunArgs = args(v)?;
        let args = a.args.unwrap_or_else(|| json!({}));
        let input = procs::manual_input(&Actor::Operator, self.fleet.clock().now(), &args);
        let run = start_run(&self.fleet, &a.name, "manual", Actor::Operator, input, 0).await?;
        Ok(json!({ "run": run }))
    }

    /// `daffy proc cancel`: the run is `cancelled` `operator`; its VM goes.
    async fn cancel_op(&self, v: Value) -> Result<Value, ErrorBody> {
        let a: CancelArgs = args(v)?;
        cancel_run(&self.fleet, a.run, Actor::Operator, a.reason).await?;
        Ok(json!({ "run": a.run, "changed": true }))
    }
}

/// Cancels `run` by `actor` (`daffy proc cancel`, the dashboard's
/// Cancel), removes the VMs of the passes it ended and wakes the dispatch.
///
/// # Errors
///
/// `not_found`, `conflict` (the run has ended), DB failures.
pub(crate) async fn cancel_run(
    fleet: &Fleet,
    run: u64,
    actor: Actor,
    reason: String,
) -> Result<(), ErrorBody> {
    let runs = Runs::new(fleet);
    let freed = runs.write(move |db| runner::cancel(db, RunId(run), &actor, &reason)).await?;
    runs.free(freed).await;
    runs.wake();
    Ok(())
}

/// Queues a run of `procedure`'s latest version (`fleetd/procedures.md`,
/// "Triggers") and wakes the dispatch. The one entry of every trigger:
/// `depth` is the causing run's + 1, or 0.
///
/// # Errors
///
/// `disabled` when procedures are off on this fleet; the refusal
/// (`kill_switch`, `disabled`, `not_found`, `queue_full`, `too_deep`);
/// DB failures.
pub(crate) async fn start_run(
    fleet: &Fleet,
    procedure: &str,
    trigger: &str,
    actor: Actor,
    input: Value,
    depth: u32,
) -> Result<RunId, ErrorBody> {
    start(fleet, (procedure, trigger), actor, (input, depth), None).await
}

/// [`start_run`] for the triggers whose refusals write one `run_refused`
/// row per procedure and code per `supervision.alert_quiet` (the trigger
/// URL; `fleetd/procedures.md`, "Triggers").
///
/// # Errors
///
/// As [`start_run`].
pub(crate) async fn start_run_quiet(
    fleet: &Fleet,
    procedure: &str,
    trigger: &str,
    actor: Actor,
    input: Value,
) -> Result<RunId, ErrorBody> {
    let quiet = fleet.settings().alert_quiet;
    start(fleet, (procedure, trigger), actor, (input, 0), Some(quiet)).await
}

async fn start(
    fleet: &Fleet,
    (procedure, trigger): (&str, &str),
    actor: Actor,
    (input, depth): (Value, u32),
    quiet: Option<std::time::Duration>,
) -> Result<RunId, ErrorBody> {
    let s = &fleet.settings().proc;
    if !s.enable {
        let hint = Some("set daffy.fleet.proc.enable and deploy".into());
        return Err(ErrorBody::new("disabled", "procedures are off on this fleet", hint));
    }
    let seed = seed();
    let (procedure, trigger, max_depth) = (procedure.to_owned(), trigger.to_owned(), s.max_depth);
    let runs = Runs::new(fleet);
    let run = runs
        .write(move |db| {
            let start = Start {
                procedure: &procedure,
                trigger: &trigger,
                actor: &actor,
                input,
                depth,
                seed,
            };
            match quiet {
                Some(q) => procs::queue_quiet(db, &start, max_depth, q),
                None => procs::queue(db, &start, max_depth),
            }
        })
        .await?;
    runs.wake();
    Ok(run)
}

/// 32 random bytes: a run's seed.
pub(crate) fn seed() -> [u8; 32] {
    let mut seed = [0u8; 32];
    seed[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    seed[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    seed
}

/// Wakes the dispatch after a trigger queued runs in a transaction of its
/// own (the fleet events follower, Slack).
pub(crate) fn wake(fleet: &Fleet) {
    fleet.shared(Wake::default).0.notify_one();
}
