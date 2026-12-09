//! A second life for a run (`fleetd/procedures.md`, "Run errors", "Fork"):
//! [`resume`] queues an ended run again on its own journal, [`fork`] makes a
//! new run from a finished one's journal up to a call. A finished run never
//! changes: a fork copies its parent's entries, and a resume of a run that
//! succeeded, or failed with a code that a fork must fix, is refused.
//!
//! Each is one transaction and one `fleet_events` row. Like a trigger, each
//! is refused while the kill switch is on, and for a procedure that is
//! disabled or deleted (invariant 6).

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::queue::RunQueued;
use super::store::transaction;
use super::{ProcedureError, get};
use crate::fleet::supervision::kill_switch;
use crate::fleet::{Actor, FleetDb, FleetKind};
use crate::procedure::journal::RunId;
use crate::procedure::runs::{self, NewRun};

type Result<T> = std::result::Result<T, ProcedureError>;

/// The `error_code`s of a run that `daffy proc resume` may queue again
/// ("Run errors"). Any other needs a fork.
pub const RESUMABLE: [&str; 6] =
    ["lost", "vm_failed", "timeout", "budget", "kill_switch", "operator"];

/// Kind `run_resumed`: an ended run is `queued` again, in the same epoch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunResumed {
    pub run: RunId,
    pub procedure: String,
    /// The `error_code` it ended with.
    pub was: String,
}

impl FleetKind for RunResumed {
    const KIND: &'static str = "run_resumed";
    const V: u32 = 1;
}

fn i(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// An ended run's row.
struct Ended {
    procedure: String,
    version: u64,
    status: String,
    code: Option<String>,
}

fn row(db: &Connection, run: RunId) -> Result<Ended> {
    db.query_row(
        "SELECT procedure, version, status, error_code FROM runs WHERE id = ?1",
        [i(run.0)],
        |r| {
            Ok(Ended {
                procedure: r.get(0)?,
                version: u64::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
                status: r.get(2)?,
                code: r.get(3)?,
            })
        },
    )
    .optional()?
    .ok_or(ProcedureError::NoRun { run: run.0 })
}

/// Why no run of `name` may be queued now: the kill switch, or the
/// procedure is disabled or deleted.
fn closed(db: &Connection, name: &str) -> Result<Option<ProcedureError>> {
    if kill_switch(db)? {
        return Ok(Some(ProcedureError::refused(
            "kill_switch",
            "the kill switch is on: no run starts".into(),
            "clear the kill switch first",
        )));
    }
    let row: Option<(bool, Option<i64>)> = db
        .query_row("SELECT enabled, deleted_at FROM procedures WHERE name = ?1", [name], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    Ok(match row {
        None => Some(ProcedureError::NotFound { name: name.to_owned() }),
        Some((_, Some(_))) => Some(ProcedureError::Deleted { name: name.to_owned() }),
        Some((false, None)) => Some(ProcedureError::refused(
            "disabled",
            format!("procedure {name} is disabled"),
            &format!("enable it with 'daffy proc enable {name}'"),
        )),
        Some((true, None)) => None,
    })
}

/// `daffy proc resume`: a run that failed or was cancelled with a code in
/// [`RESUMABLE`] is `queued` again: the same epoch and journal, so its next
/// pass replays; a new `queued_at` (`limits.max_passes` counts from it) and
/// `started_at` (the timeout's).
///
/// # Errors
///
/// [`ProcedureError::NoRun`]; [`ProcedureError::NotResumable`] for a run
/// not ended, one that succeeded or a code a fork must fix; the refusals of
/// [`closed`]; SQLite failures.
pub fn resume(db: &mut FleetDb, run: RunId, by: &Actor) -> Result<RunId> {
    transaction(db, |tx| {
        let r = row(tx.db(), run)?;
        let code = r.code.clone().unwrap_or_default();
        let ended = ["failed", "cancelled"].contains(&r.status.as_str());
        if !ended || !RESUMABLE.contains(&code.as_str()) {
            return Err(ProcedureError::NotResumable {
                run: run.0,
                status: r.status,
                code: r.code,
            });
        }
        if let Some(refused) = closed(tx.db(), &r.procedure)? {
            return Err(refused);
        }
        tx.db().execute(
            "UPDATE runs SET status = 'queued', error_code = NULL, error = NULL, ended_at = NULL,
                             started_at = NULL, queued_at = ?2
              WHERE id = ?1",
            params![i(run.0), tx.now().as_millis()],
        )?;
        tx.append(by, None, &RunResumed { run, procedure: r.procedure, was: code })?;
        Ok(run)
    })
}

/// `daffy proc fork`: a new run of `parent`'s procedure at `version` (the
/// parent's when `None`), `trigger = fork`, with the parent's `input`,
/// `seed` and `depth`. Its epoch 1 journal is `procedure::fork` of the
/// parent's current epoch: calls `1..at-1`, copied `Done`. Another
/// version's script must make those calls as the parent did, or its run
/// fails `journal_diverged` at the first that differs (the replay decision).
///
/// # Errors
///
/// [`ProcedureError::NoRun`]; [`ProcedureError::NotEnded`] for a parent not
/// ended; [`ProcedureError::NoVersion`]; the fork's (`out_of_range`,
/// `unfinished`); the refusals of [`closed`]; SQLite failures.
pub fn fork(
    db: &mut FleetDb,
    parent: RunId,
    at: u32,
    version: Option<u64>,
    by: &Actor,
) -> Result<RunId> {
    transaction(db, |tx| {
        let r = row(tx.db(), parent)?;
        if !super::runner::ENDED.contains(&r.status.as_str()) {
            return Err(ProcedureError::NotEnded { run: parent.0, status: r.status });
        }
        let version = version.unwrap_or(r.version);
        get(tx.db(), &r.procedure, version)?;
        if let Some(refused) = closed(tx.db(), &r.procedure)? {
            return Err(refused);
        }
        let (input, seed, depth): (String, Vec<u8>, u32) = tx.db().query_row(
            "SELECT input, seed, depth FROM runs WHERE id = ?1",
            [i(parent.0)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let mut seed32 = [0u8; 32];
        if let Some(bytes) = seed.get(..32) {
            seed32.copy_from_slice(bytes);
        }
        let new = NewRun {
            procedure: r.procedure,
            version,
            trigger: "fork".into(),
            actor: by.to_string(),
            input: serde_json::from_str(&input).map_err(crate::fleet::FleetError::from)?,
            seed: seed32,
            depth,
            fork_of: Some((parent, at)),
        };
        let run = runs::insert(tx, &new)?;
        runs::copy_fork(tx, parent, at, run)?;
        let queued = RunQueued { run, procedure: new.procedure, version, trigger: new.trigger };
        tx.append(by, None, &queued)?;
        Ok(run)
    })
}

#[cfg(test)]
#[path = "redo_tests.rs"]
mod tests;
