//! A run's budgets and the caps' models at the model proxy
//! (`fleetd/procedures.md`, "Model proxy and gateway", "Budgets"): check 5's
//! caps `models` and check 6 of a run's agent call, the run's cost in
//! `runs.cost_micros`, and the run's end on a budget refusal (K11).
//!
//! A run's cost is the sum of `model_calls` of `run-<id>` and
//! `run-<id>/…` (the roll-up of A10), every pass and call together. No
//! agent's `limits.daily_cost` counts it; the fleet budget does. fleetd
//! never resumes a run: `daffy proc resume` runs it on once the operator
//! raised the budget.

use rusqlite::{Connection, OptionalExtension, params};

use super::caps::{caps, model_refusal};
use super::runner::{Freed, Terminal, finish};
use super::store::transaction;
use super::{ProcedureError, latest};
use crate::Timestamp;
use crate::fleet::{Actor, FleetDb};
use crate::procedure::journal::RunId;
use crate::procedure::passes::End;
use crate::proxy::calls::{self, IN_FLIGHT};
use crate::proxy::{Code, DAY_MS, Refusal, Stop, micros};
use crate::units::Usd;

/// The refusals that end the run whose call they refuse: the run fails
/// `budget` with the refusal's text.
#[must_use]
pub fn ends_run(code: Code) -> bool {
    matches!(code, Code::RunBudget | Code::ProcBudget | Code::FleetBudget)
}

fn refuse(code: Code, text: String) -> Result<(), Stop> {
    Err(Stop::Refused(Refusal::new(code, text)))
}

fn failed(e: &ProcedureError) -> Stop {
    Stop::Failed(e.to_string())
}

fn path(run: RunId) -> String {
    format!("run-{}", run.0)
}

/// Checks 5 (the caps' `models`) and 6 of a call of `run` with
/// `model` at `now`, in this order: the caps' models
/// (`model_not_allowed`), the run's `limits.cost` (`run_budget`), the
/// procedure's `daily_cost` cap (`proc_budget`), the fleet budget
/// (`fleet_budget`). The run's cost cap is the `limits.cost` of its
/// procedure's latest version: a push raises it for a run that has not
/// ended, so `daffy proc resume` runs it on.
///
/// # Errors
///
/// [`Stop::Refused`] with the first failed check; [`Stop::Failed`], a
/// failed read of the caps among them.
pub fn check(db: &Connection, run: RunId, model: &str, now: Timestamp) -> Result<(), Stop> {
    let procedure: Option<String> = db
        .query_row("SELECT procedure FROM runs WHERE id = ?1", [i(run.0)], |r| r.get(0))
        .optional()?;
    if let Some(procedure) = &procedure {
        if let Some(text) = model_refusal(db, procedure, model).map_err(|e| failed(&e))? {
            return refuse(Code::ModelNotAllowed, text);
        }
        run_cost(db, run, procedure)?;
        proc_cost(db, run, procedure, now)?;
    }
    fleet_cost(db, run, now)
}

fn i(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// `run_budget`: the run's cost, all time, against `limits.cost`.
fn run_cost(db: &Connection, run: RunId, procedure: &str) -> Result<(), Stop> {
    let cost = latest(db, procedure).map_err(|e| failed(&e))?.meta.limits.cost;
    let cap = Usd(u64::try_from(micros(cost)).unwrap_or(0));
    let spent = calls::spent_after(db, Some(&path(run)), i64::MIN, IN_FLIGHT)?;
    if spent < cap.0 {
        return Ok(());
    }
    refuse(
        Code::RunBudget,
        format!(
            "run {} of {procedure} spent ${}. Its limits.cost is ${cap}. Raise limits.cost (daffy proc push), then daffy proc resume {}.",
            run.0,
            Usd(spent),
            run.0,
        ),
    )
}

/// `proc_budget`: every run of the procedure in the last 24 h, against
/// its caps' `daily_cost`.
fn proc_cost(db: &Connection, run: RunId, procedure: &str, now: Timestamp) -> Result<(), Stop> {
    let Some(cap) = caps(db, procedure).map_err(|e| failed(&e))?.daily_cost else { return Ok(()) };
    let spent = procedure_spent(db, procedure, now)?;
    if spent < cap.0 {
        return Ok(());
    }
    refuse(
        Code::ProcBudget,
        format!(
            "procedure {procedure} spent ${} in the last 24 h. Its daily_cost cap is ${cap}. Raise it with daffy proc cap {procedure} --daily <usd> or turn it off with --daily off, then daffy proc resume {}.",
            Usd(spent),
            run.0,
        ),
    )
}

/// The cost of every run of `procedure` in the 24 h before `now`, a call
/// in flight at [`IN_FLIGHT`]. Only a run not ended, or ended in the
/// window, can have a call in it.
///
/// # Errors
///
/// SQLite failures.
pub fn procedure_spent(db: &Connection, procedure: &str, now: Timestamp) -> rusqlite::Result<u64> {
    let since = now.as_millis() - DAY_MS;
    let mut stmt = db.prepare_cached(
        "SELECT id FROM runs WHERE procedure = ?1 AND (ended_at IS NULL OR ended_at > ?2)",
    )?;
    let ids: Vec<i64> = stmt
        .query_map(params![procedure, since], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut sum = 0u64;
    for id in ids {
        sum += calls::spent_after(db, Some(&format!("run-{id}")), since, IN_FLIGHT)?;
    }
    Ok(sum)
}

/// `fleet_budget`: the fleet's 24 h cost against the fleet budget.
fn fleet_cost(db: &Connection, run: RunId, now: Timestamp) -> Result<(), Stop> {
    let Some(cap) = calls::fleet_budget(db)? else { return Ok(()) };
    let spent = calls::spent(db, None, now)?;
    if spent < cap.0 {
        return Ok(());
    }
    refuse(
        Code::FleetBudget,
        format!(
            "the fleet spent ${} in the last 24 h. The fleet budget is ${cap}. Raise it with daffy fleet budget <usd> or turn it off with daffy fleet budget --off, then daffy proc resume {}.",
            Usd(spent),
            run.0,
        ),
    )
}

/// Sets `runs.cost_micros` of `run` to its calls' cost so far (a call in
/// flight counts 0), for the dashboard and `daffy proc runs`. fleetd runs
/// it once a call of the run has its cost.
///
/// # Errors
///
/// SQLite failures.
pub fn roll_up(db: &mut FleetDb, run: RunId) -> crate::fleet::Result<()> {
    db.transaction(|tx| {
        let cost = calls::spent_after(tx.db(), Some(&path(run)), i64::MIN, Usd(0))?;
        tx.db().execute(
            "UPDATE runs SET cost_micros = ?2 WHERE id = ?1",
            params![i(run.0), i(cost)],
        )?;
        Ok(())
    })
}

/// Fails `run` `budget` with the refusal's `message` (K11), unless it
/// has ended; its live pass ends and its VM is fleetd's to remove.
///
/// # Errors
///
/// SQLite failures.
pub fn fail(db: &mut FleetDb, run: RunId, message: &str) -> Result<Vec<Freed>, ProcedureError> {
    transaction(db, |tx| {
        let end = Terminal::Failed { code: "budget".into(), message: message.to_owned() };
        finish(tx, run, &end, End::Done, &Actor::Fleetd)
    })
}
