//! A run's passes in `fleet.db` (`fleetd/procedures.md`, "Tables",
//! "Run VMs"): the `run_passes` table and its `fleet_events` kinds. A pass
//! is one VM's try at a run; it is live from [`start`] until [`end`].
//!
//! [`start`] inserts the row before fleetd asks for the VM (invariant 1)
//! and holds the fleet-wide cap in the same transaction (invariant 2).

use std::collections::BTreeSet;
use std::time::Duration;

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};

use super::journal::RunId;
use super::vms::vm_name;
use crate::Timestamp;
use crate::fleet::{Actor, FleetKind, FleetTx, Result, Schema};

/// `run_passes`. Never rename `procedure_vms`.
pub const SCHEMA: Schema = Schema {
    feature: "procedure_vms",
    migrations: &[
        // 1: one row per pass of a run, and its VM.
        "CREATE TABLE run_passes (
           run         INTEGER NOT NULL REFERENCES runs(id),
           pass        INTEGER NOT NULL,
           epoch       INTEGER NOT NULL,
           vm          TEXT    NOT NULL,
           runtime     TEXT,
           created_at  INTEGER NOT NULL,
           first_seen  INTEGER,
           heartbeat   INTEGER,
           ended_at    INTEGER,
           end         TEXT,
           vm_removed  INTEGER,
           PRIMARY KEY (run, pass)
         );
         CREATE INDEX run_passes_live ON run_passes(ended_at, created_at);",
    ],
};

/// How a pass ended: the `end` column. Never rename one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum End {
    /// The run ended (any terminal status).
    Done,
    /// No heartbeat, no VM in `ls`, or the runner's child crashed.
    Lost,
    /// `new` failed, or the runner never asked within `bootTimeout`.
    VmFailed,
    /// The run was cancelled.
    Cancelled,
    /// A newer pass of the run took over.
    Stale,
}

impl End {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Lost => "lost",
            Self::VmFailed => "vm_failed",
            Self::Cancelled => "cancelled",
            Self::Stale => "stale",
        }
    }
}

/// One live pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pass {
    pub run: RunId,
    pub pass: u32,
    pub epoch: u32,
    pub vm: String,
    pub created_at: Timestamp,
    /// The runner's first request; `None` while the VM boots.
    pub first_seen: Option<Timestamp>,
}

/// Kind `run_pass_started`: fleetd made a pass's row and asks for its VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunPassStarted {
    pub run: RunId,
    pub pass: u32,
    pub epoch: u32,
    pub vm: String,
}

impl FleetKind for RunPassStarted {
    const KIND: &'static str = "run_pass_started";
    const V: u32 = 1;
}

/// Kind `run_pass_ended`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunPassEnded {
    pub run: RunId,
    pub pass: u32,
    pub end: End,
}

impl FleetKind for RunPassEnded {
    const KIND: &'static str = "run_pass_ended";
    const V: u32 = 1;
}

/// Kind `proc_vm_removed`: `rm` of a pass's VM succeeded. `orphan`: no
/// `run_passes` row named it (a lost `fleet.db`), so the sweep raised
/// `proc_vm_orphan` too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcVmRemoved {
    pub vm: String,
    pub run: RunId,
    pub pass: u32,
    pub orphan: bool,
}

impl FleetKind for ProcVmRemoved {
    const KIND: &'static str = "proc_vm_removed";
    const V: u32 = 1;
}

/// Why [`start`] made no pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Full {
    /// `max` passes are live: the run waits `queued` for a slot.
    Cap { max: u32 },
}

fn i(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn ms(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

const SELECT: &str = "SELECT run, pass, epoch, vm, created_at, first_seen FROM run_passes";

fn decode(r: &Row<'_>) -> rusqlite::Result<Pass> {
    let run: i64 = r.get(0)?;
    Ok(Pass {
        run: RunId(u64::try_from(run).unwrap_or(0)),
        pass: r.get(1)?,
        epoch: r.get(2)?,
        vm: r.get(3)?,
        created_at: Timestamp(r.get(4)?),
        first_seen: r.get::<_, Option<i64>>(5)?.map(Timestamp),
    })
}

/// The live passes (no `ended_at`), oldest first.
///
/// # Errors
///
/// SQLite failures.
pub fn live(db: &Connection) -> Result<Vec<Pass>> {
    let mut stmt = db.prepare_cached(&format!(
        "{SELECT} WHERE ended_at IS NULL ORDER BY created_at, run, pass"
    ))?;
    let rows = stmt.query_map([], decode)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The run and pass of each live pass, for [`super::vms::sweep`].
///
/// # Errors
///
/// SQLite failures.
pub fn live_keys(db: &Connection) -> Result<BTreeSet<(RunId, u32)>> {
    Ok(live(db)?.into_iter().map(|p| (p.run, p.pass)).collect())
}

/// Starts `run`'s next pass in `epoch` with its VM named for `fleet_vm`,
/// unless `max` passes are live. Appends `run_pass_started`.
///
/// # Errors
///
/// SQLite failures, among them a `run` with no `runs` row.
pub fn start(
    tx: &mut FleetTx<'_>,
    run: RunId,
    epoch: u32,
    fleet_vm: &str,
    max: u32,
) -> Result<std::result::Result<Pass, Full>> {
    let db = tx.db();
    let active: u32 =
        db.query_row("SELECT COUNT(*) FROM run_passes WHERE ended_at IS NULL", [], |r| r.get(0))?;
    if active >= max {
        return Ok(Err(Full::Cap { max }));
    }
    let pass: u32 = db.query_row(
        "SELECT COALESCE(MAX(pass), 0) + 1 FROM run_passes WHERE run = ?1",
        [i(run.0)],
        |r| r.get(0),
    )?;
    let vm = vm_name(fleet_vm, run, pass);
    let now = tx.now();
    db.execute(
        "INSERT INTO run_passes (run, pass, epoch, vm, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![i(run.0), pass, epoch, vm, now.as_millis()],
    )?;
    tx.append(&Actor::Fleetd, None, &RunPassStarted { run, pass, epoch, vm: vm.clone() })?;
    Ok(Ok(Pass { run, pass, epoch, vm, created_at: now, first_seen: None }))
}

/// Records the runner's first request of a live pass, with its runtime
/// string. False when the pass is not live or was seen already.
///
/// # Errors
///
/// SQLite failures.
pub fn seen(tx: &FleetTx<'_>, run: RunId, pass: u32, runtime: &str) -> Result<bool> {
    let changed = tx.db().execute(
        "UPDATE run_passes SET first_seen = ?3, heartbeat = ?3, runtime = ?4
          WHERE run = ?1 AND pass = ?2 AND ended_at IS NULL AND first_seen IS NULL",
        params![i(run.0), pass, tx.now().as_millis(), runtime],
    )?;
    Ok(changed == 1)
}

/// A heartbeat of a live pass: its time, and the runtime string if it has
/// none yet.
///
/// # Errors
///
/// SQLite failures.
pub fn beat(tx: &FleetTx<'_>, run: RunId, pass: u32, runtime: &str) -> Result<()> {
    tx.db().execute(
        "UPDATE run_passes SET heartbeat = ?3,
                runtime = CASE WHEN COALESCE(runtime, '') = '' THEN ?4 ELSE runtime END
          WHERE run = ?1 AND pass = ?2 AND ended_at IS NULL",
        params![i(run.0), pass, tx.now().as_millis(), runtime],
    )?;
    Ok(())
}

/// The live passes whose runner has asked and whose last heartbeat is at or
/// before `before` (now less `lostAfter`): lost ("Lost passes").
///
/// # Errors
///
/// SQLite failures.
pub fn silent(db: &Connection, before: Timestamp) -> Result<Vec<Pass>> {
    let mut stmt = db.prepare_cached(&format!(
        "{SELECT} WHERE ended_at IS NULL AND first_seen IS NOT NULL AND heartbeat <= ?1
          ORDER BY created_at, run, pass"
    ))?;
    let rows = stmt.query_map([before.as_millis()], decode)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Ends a live pass with `end` and appends `run_pass_ended`. Returns its
/// VM, or `None` when the pass is not live (ended already, or no row).
///
/// # Errors
///
/// SQLite failures.
pub fn end(tx: &mut FleetTx<'_>, run: RunId, pass: u32, how: End) -> Result<Option<String>> {
    let now = tx.now();
    let db = tx.db();
    let changed = db.execute(
        "UPDATE run_passes SET ended_at = ?3, end = ?4
          WHERE run = ?1 AND pass = ?2 AND ended_at IS NULL",
        params![i(run.0), pass, now.as_millis(), how.as_str()],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    let vm: String = db.query_row(
        "SELECT vm FROM run_passes WHERE run = ?1 AND pass = ?2",
        params![i(run.0), pass],
        |r| r.get(0),
    )?;
    tx.append(&Actor::Fleetd, None, &RunPassEnded { run, pass, end: how })?;
    Ok(Some(vm))
}

/// Records that `rm` removed `vm`, the VM of `run`'s `pass`, and
/// appends `proc_vm_removed`. Returns whether it was an orphan: no row
/// named it.
///
/// # Errors
///
/// SQLite failures.
pub fn removed(tx: &mut FleetTx<'_>, vm: &str, run: RunId, pass: u32) -> Result<bool> {
    let changed = tx.db().execute(
        "UPDATE run_passes SET vm_removed = ?4 WHERE run = ?1 AND pass = ?2 AND vm = ?3",
        params![i(run.0), pass, vm, tx.now().as_millis()],
    )?;
    let orphan = changed == 0;
    tx.append(&Actor::Fleetd, None, &ProcVmRemoved { vm: vm.to_owned(), run, pass, orphan })?;
    Ok(orphan)
}

/// The live passes whose runner has not asked within `boot_timeout` of
/// their VM's `new`: each ends `vm_failed` ("Run lifecycle").
///
/// # Errors
///
/// SQLite failures.
pub fn overdue(db: &Connection, now: Timestamp, boot_timeout: Duration) -> Result<Vec<Pass>> {
    let before = now.as_millis().saturating_sub(ms(boot_timeout));
    let mut stmt = db.prepare_cached(&format!(
        "{SELECT} WHERE ended_at IS NULL AND first_seen IS NULL AND created_at <= ?1
          ORDER BY created_at, run, pass"
    ))?;
    let rows = stmt.query_map([before], decode)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
#[path = "passes_tests.rs"]
mod tests;
