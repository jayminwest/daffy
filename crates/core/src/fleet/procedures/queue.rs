//! Runs from trigger to start (`fleetd/procedures.md`, "Run lifecycle",
//! "Triggers"): [`queue`], the one entry every trigger calls; the runs the
//! dispatch may start now ([`startable`], [`starting`]).
//!
//! A trigger queues a run (`run_queued`) or is refused with a code
//! (`run_refused`), in one transaction. The run pins the latest version,
//! its `input` and its seed at that moment; they never change.

use std::collections::BTreeMap;
use std::time::Duration;

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::store::transaction;
use super::{ProcedureError, get, latest};
use crate::Timestamp;
use crate::fleet::supervision::kill_switch;
use crate::fleet::{Actor, FleetDb, FleetKind, FleetTx};
use crate::procedure::journal::RunId;
use crate::procedure::runs::{self, NewRun};
use crate::timefmt::rfc3339;

type Result<T> = std::result::Result<T, ProcedureError>;

/// What a trigger asks for.
#[derive(Debug, Clone, PartialEq)]
pub struct Start<'a> {
    pub procedure: &'a str,
    /// `manual`, `schedule`, `agent`, `url`, `fleet` or `slack`.
    pub trigger: &'a str,
    /// Who or what started it.
    pub actor: &'a Actor,
    /// The run's `input` (`core/procedure.md`, "Input").
    pub input: Value,
    /// The `depth` of the run that caused the trigger, + 1; 0 for none.
    pub depth: u32,
    /// 32 random bytes: the seed of the script's `Math.random`.
    pub seed: [u8; 32],
}

/// Kind `run_queued`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunQueued {
    pub run: RunId,
    pub procedure: String,
    pub version: u64,
    pub trigger: String,
}

impl FleetKind for RunQueued {
    const KIND: &'static str = "run_queued";
    const V: u32 = 1;
}

/// Kind `run_refused`: a trigger that queued no run, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRefused {
    pub procedure: String,
    pub trigger: String,
    pub code: String,
}

impl FleetKind for RunRefused {
    const KIND: &'static str = "run_refused";
    const V: u32 = 1;
}

/// The `input` of a manual run: `{trigger: {kind: "manual", by, at}, args}`.
#[must_use]
pub fn manual_input(by: &Actor, at: Timestamp, args: &Value) -> Value {
    json!({ "trigger": { "kind": "manual", "by": by.to_string(), "at": rfc3339(at) }, "args": args })
}

/// Queues a run of `start.procedure`'s latest version, or refuses it. Either
/// way one `fleet_events` row records it. `max_depth` is
/// `daffy.fleet.proc.maxDepth`.
///
/// # Errors
///
/// The refusal: [`ProcedureError::Refused`] (`kill_switch`, `disabled`,
/// `queue_full`, `too_deep`), [`ProcedureError::NotFound`] or
/// [`ProcedureError::Deleted`]; SQLite failures.
pub fn queue(db: &mut FleetDb, start: &Start<'_>, max_depth: u32) -> Result<RunId> {
    transaction(db, |tx| queue_in(tx, start, max_depth, None))?
}

/// [`queue`], but a refusal writes its `run_refused` row only when none of
/// the same procedure and code is younger than `quiet`
/// (`supervision.alert_quiet`): the url, fleet and slack triggers, which
/// strangers or a busy fleet can repeat at will.
///
/// # Errors
///
/// As [`queue`].
pub fn queue_quiet(
    db: &mut FleetDb,
    start: &Start<'_>,
    max_depth: u32,
    quiet: Duration,
) -> Result<RunId> {
    transaction(db, |tx| queue_in(tx, start, max_depth, Some(quiet)))?
}

/// [`queue`] inside the caller's transaction, so a trigger can queue in the
/// transaction that records its cause (a Slack event's `slack_seen`, the
/// fleet events cursor). The outer error is a failed write; the inner one
/// the refusal, whose row is written (unless `quiet` drops it) and must be
/// committed.
///
/// # Errors
///
/// SQLite failures.
pub fn queue_in(
    tx: &mut FleetTx<'_>,
    start: &Start<'_>,
    max_depth: u32,
    quiet: Option<Duration>,
) -> Result<std::result::Result<RunId, ProcedureError>> {
    let refused = match check(tx.db(), start, max_depth)? {
        Ok(version) => {
            let new = NewRun {
                procedure: start.procedure.to_owned(),
                version,
                trigger: start.trigger.to_owned(),
                actor: start.actor.to_string(),
                input: start.input.clone(),
                seed: start.seed,
                depth: start.depth,
                fork_of: None,
            };
            let run = runs::insert(tx, &new)?;
            let row = RunQueued { run, procedure: new.procedure, version, trigger: new.trigger };
            tx.append(start.actor, None, &row)?;
            return Ok(Ok(run));
        }
        Err(refused) => refused,
    };
    let row = RunRefused {
        procedure: start.procedure.to_owned(),
        trigger: start.trigger.to_owned(),
        code: refused.code().to_owned(),
    };
    let lately = match quiet {
        Some(q) => refused_lately(tx, &row, q)?,
        None => false,
    };
    if !lately {
        tx.append(start.actor, None, &row)?;
    }
    Ok(Err(refused))
}

/// Whether a `run_refused` row of `row`'s procedure and code is younger
/// than `quiet`.
fn refused_lately(tx: &FleetTx<'_>, row: &RunRefused, quiet: Duration) -> Result<bool> {
    let since = tx.now().as_millis() - i64::try_from(quiet.as_millis()).unwrap_or(i64::MAX);
    let found: Option<i64> = tx
        .db()
        .query_row(
            "SELECT 1 FROM fleet_events WHERE kind = 'run_refused' AND ts > ?1
               AND json_extract(payload, '$.procedure') = ?2
               AND json_extract(payload, '$.code') = ?3 LIMIT 1",
            params![since, row.procedure, row.code],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// The version a run of `start` pins, or why none may start.
fn check(
    db: &rusqlite::Connection,
    start: &Start<'_>,
    max_depth: u32,
) -> Result<std::result::Result<u64, ProcedureError>> {
    let name = start.procedure;
    if kill_switch(db)? {
        return Ok(Err(ProcedureError::refused(
            "kill_switch",
            "the kill switch is on: no trigger starts a run".into(),
            "clear the kill switch first",
        )));
    }
    let row: Option<(bool, Option<i64>)> = db
        .query_row("SELECT enabled, deleted_at FROM procedures WHERE name = ?1", [name], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    match row {
        None => return Ok(Err(ProcedureError::NotFound { name: name.to_owned() })),
        Some((_, Some(_))) => return Ok(Err(ProcedureError::Deleted { name: name.to_owned() })),
        Some((false, None)) => {
            return Ok(Err(ProcedureError::refused(
                "disabled",
                format!("procedure {name} is disabled"),
                &format!("enable it with 'daffy proc enable {name}'"),
            )));
        }
        Some((true, None)) => {}
    }
    let version = latest(db, name)?;
    let queued: u32 = db.query_row(
        "SELECT COUNT(*) FROM runs WHERE procedure = ?1 AND status = 'queued'",
        [name],
        |r| r.get(0),
    )?;
    let max = version.meta.limits.queue_max;
    if queued >= max {
        return Ok(Err(ProcedureError::refused(
            "queue_full",
            format!("procedure {name} has {queued} runs queued (limits.queue_max is {max})"),
            &format!("wait for them to start; 'daffy proc runs {name} --status queued' lists them"),
        )));
    }
    if start.depth >= max_depth {
        return Ok(Err(ProcedureError::refused(
            "too_deep",
            format!(
                "run of {name} refused: a chain of triggers is {} runs deep (daffy.fleet.proc.maxDepth is {max_depth})",
                start.depth + 1
            ),
            "check which procedures trigger each other ('daffy proc ls')",
        )));
    }
    Ok(Ok(version.head.version))
}

/// The queued runs that may start now, oldest first, fleet-wide, with their
/// epoch: those with no live pass, within `limits.concurrency` of their
/// version. `daffy.fleet.proc.maxVms` is the pass's own check.
///
/// # Errors
///
/// SQLite failures; a version that is not readable.
pub fn startable(db: &rusqlite::Connection) -> Result<Vec<(RunId, u32)>> {
    const LIVE: &str =
        "EXISTS (SELECT 1 FROM run_passes p WHERE p.run = r.id AND p.ended_at IS NULL)";
    let mut active: BTreeMap<String, u32> = BTreeMap::new();
    let mut stmt = db.prepare_cached(&format!(
        "SELECT procedure, COUNT(*) FROM runs r
          WHERE status IN ('starting', 'running') OR (status = 'queued' AND {LIVE})
          GROUP BY procedure"
    ))?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))? {
        let (name, n) = row?;
        active.insert(name, n);
    }
    let mut stmt = db.prepare_cached(&format!(
        "SELECT id, procedure, version, epoch FROM runs r
          WHERE status = 'queued' AND NOT {LIVE} ORDER BY queued_at, id"
    ))?;
    let queued = stmt
        .query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<(i64, String, i64, u32)>>>()?;
    let mut limits: BTreeMap<(String, i64), u32> = BTreeMap::new();
    let mut out = Vec::new();
    for (id, name, version, epoch) in queued {
        let key = (name.clone(), version);
        let max = if let Some(max) = limits.get(&key) {
            *max
        } else {
            let v = u64::try_from(version).unwrap_or(0);
            let max = get(db, &name, v)?.meta.limits.concurrency;
            limits.insert(key, max);
            max
        };
        let now = active.entry(name).or_default();
        if *now < max {
            *now += 1;
            out.push((RunId(u64::try_from(id).unwrap_or(0)), epoch));
        }
    }
    Ok(out)
}

/// A queued run whose pass `pass` has its VM: `starting`, and its
/// `started_at` (the timeout's start) unless it has one. False when it is
/// no longer queued (its runner asked first, or it was cancelled) or
/// `pass` has ended: a dispatch that made the VM of a pass a cancel
/// ended, after a resume queued the run again, leaves it queued for its
/// next pass instead of `starting` with no pass.
///
/// # Errors
///
/// SQLite failures.
pub fn starting(db: &mut FleetDb, run: RunId, pass: u32) -> Result<bool> {
    transaction(db, |tx| {
        let changed = tx.db().execute(
            "UPDATE runs SET status = 'starting', started_at = COALESCE(started_at, ?2)
              WHERE id = ?1 AND status = 'queued'
                AND EXISTS (SELECT 1 FROM run_passes p
                             WHERE p.run = ?1 AND p.pass = ?3 AND p.ended_at IS NULL)",
            params![i64::try_from(run.0).unwrap_or(i64::MAX), tx.now().as_millis(), pass],
        )?;
        Ok(changed == 1)
    })
}
