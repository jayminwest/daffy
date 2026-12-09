//! The reads behind `daffy proc ls`, `runs`, `status` and `diff`
//! (`fleetd/procedures.md`, "Commands"): the live procedures with their
//! latest version and last run, the runs newest first, a run's journal,
//! and the meta fields two versions differ in.

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use serde_json::Value;

use super::store::{known, latest};
use super::{ProcedureError, VersionHead};
use crate::Timestamp;
use crate::fleet::FleetError;
use crate::procedure::journal::{Outcome, RunId};
use crate::procedure::{Meta, next_fire as cron_fire, runs as journal_rows};

type Result<T> = std::result::Result<T, ProcedureError>;

/// A procedure as `daffy proc ls` shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Listed {
    pub name: String,
    pub enabled: bool,
    /// Its latest version.
    pub version: VersionHead,
    pub label: String,
    pub description: String,
    /// The kinds of trigger its latest meta has, besides manual:
    /// `schedule`, `agent`, `url`, `fleet`, `slack`.
    pub triggers: Vec<String>,
    pub last_run: Option<RunRow>,
    /// The next fire of its schedule ([`next_fire`]).
    pub next_fire: Option<Timestamp>,
}

/// A row of `runs`, without its seed.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunRow {
    pub run: u64,
    pub procedure: String,
    pub version: u64,
    pub trigger: String,
    pub actor: String,
    pub input: Value,
    pub depth: u32,
    pub parent_run: Option<u64>,
    pub fork_at: Option<u32>,
    pub epoch: u32,
    pub status: String,
    pub error_code: Option<String>,
    pub error: Option<String>,
    pub result: Option<Value>,
    pub cost_micros: u64,
    pub queued_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub ended_at: Option<Timestamp>,
}

/// Which runs [`runs`] reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFilter {
    /// Only this procedure's.
    pub procedure: Option<String>,
    /// Only runs in this status.
    pub status: Option<String>,
    /// At most this many, newest first.
    pub limit: usize,
}

/// One call of a run's current epoch, as `daffy proc status` shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Call {
    pub n: u32,
    pub kind: String,
    pub name: String,
    pub args: Value,
    /// `started` or `done`.
    pub state: String,
    /// `ok` or `error` once done.
    pub outcome: Option<String>,
    pub error_code: Option<String>,
    pub error: Option<String>,
    pub result: Option<Value>,
    pub pass: u32,
    pub tries: u32,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
    pub copied_from: Option<u64>,
}

/// One pass of a run, as `daffy proc status --json` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PassRow {
    pub pass: u32,
    pub epoch: u32,
    pub vm: String,
    /// The runner's runtime string, once it asked.
    pub runtime: Option<String>,
    pub created_at: Timestamp,
    pub first_seen: Option<Timestamp>,
    pub heartbeat: Option<Timestamp>,
    pub ended_at: Option<Timestamp>,
    /// `done`, `lost`, `vm_failed`, `cancelled` or `stale` once ended.
    pub end: Option<String>,
    pub vm_removed: Option<Timestamp>,
}

/// Every procedure that is not deleted, by name, with its next fire after
/// `now`.
///
/// # Errors
///
/// SQLite failures; a stored row this binary cannot read.
pub fn procedures(db: &Connection, now: Timestamp) -> Result<Vec<Listed>> {
    let mut stmt = db.prepare_cached(
        "SELECT name, enabled FROM procedures WHERE deleted_at IS NULL ORDER BY name",
    )?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(name, enabled)| {
            let v = latest(db, &name)?;
            let filter = RunFilter { procedure: Some(name.clone()), status: None, limit: 1 };
            let last_run = runs(db, &filter)?.into_iter().next();
            Ok(Listed {
                name,
                enabled,
                label: v.head.label(),
                description: v.meta.description.clone(),
                triggers: triggers(&v.meta),
                next_fire: next_fire(&v.meta, enabled, now),
                version: v.head,
                last_run,
            })
        })
        .collect()
}

/// The next scheduled fire after `now` of a procedure with `meta` (its
/// latest version's): the earliest of its `trigger.schedule` entries'.
/// `None` with no entry, or while it is disabled: a disabled procedure's
/// fires pass with no run (`fleetd/procedures.md`, "Triggers").
#[must_use]
pub fn next_fire(meta: &Meta, enabled: bool, now: Timestamp) -> Option<Timestamp> {
    if !enabled {
        return None;
    }
    meta.trigger.schedule.iter().filter_map(|s| cron_fire(&s.cron, &s.tz, now)).min()
}

fn triggers(m: &Meta) -> Vec<String> {
    let t = &m.trigger;
    [
        ("schedule", !t.schedule.is_empty()),
        ("agent", !t.agents.is_empty()),
        ("url", t.url),
        ("fleet", !t.fleet.is_empty()),
        ("slack", !t.slack.is_empty()),
    ]
    .into_iter()
    .filter(|(_, on)| *on)
    .map(|(kind, _)| kind.to_owned())
    .collect()
}

const RUN: &str = "SELECT id, procedure, version, trigger, actor, input, depth, parent_run, \
                   fork_at, epoch, status, error_code, error, result, cost_micros, queued_at, \
                   started_at, ended_at FROM runs";

fn bad(i: usize, e: &dyn std::fmt::Display) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, e.to_string().into())
}

fn u(i: usize, v: i64) -> rusqlite::Result<u64> {
    u64::try_from(v).map_err(|e| bad(i, &e))
}

fn json(i: usize, text: Option<String>) -> rusqlite::Result<Option<Value>> {
    text.map(|t| serde_json::from_str(&t).map_err(|e| bad(i, &e))).transpose()
}

fn run_row(r: &Row<'_>) -> rusqlite::Result<RunRow> {
    Ok(RunRow {
        run: u(0, r.get(0)?)?,
        procedure: r.get(1)?,
        version: u(2, r.get(2)?)?,
        trigger: r.get(3)?,
        actor: r.get(4)?,
        input: json(5, Some(r.get(5)?))?.unwrap_or_default(),
        depth: r.get(6)?,
        parent_run: r.get::<_, Option<i64>>(7)?.map(|p| u(7, p)).transpose()?,
        fork_at: r.get(8)?,
        epoch: r.get(9)?,
        status: r.get(10)?,
        error_code: r.get(11)?,
        error: r.get(12)?,
        result: json(13, r.get(13)?)?,
        cost_micros: u(14, r.get(14)?)?,
        queued_at: Timestamp(r.get(15)?),
        started_at: r.get::<_, Option<i64>>(16)?.map(Timestamp),
        ended_at: r.get::<_, Option<i64>>(17)?.map(Timestamp),
    })
}

/// The runs `filter` names, newest first.
///
/// # Errors
///
/// [`ProcedureError::NotFound`] for a procedure that never existed;
/// SQLite failures.
pub fn runs(db: &Connection, filter: &RunFilter) -> Result<Vec<RunRow>> {
    if let Some(name) = &filter.procedure {
        known(db, name)?;
    }
    let sql = format!(
        "{RUN} WHERE (?1 IS NULL OR procedure = ?1) AND (?2 IS NULL OR status = ?2) \
         ORDER BY id DESC LIMIT ?3"
    );
    let mut stmt = db.prepare_cached(&sql)?;
    let limit = i64::try_from(filter.limit).unwrap_or(i64::MAX);
    let rows = stmt.query_map(params![filter.procedure, filter.status, limit], run_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Run `run`.
///
/// # Errors
///
/// [`ProcedureError::NoRun`]; SQLite failures.
pub fn run(db: &Connection, run: u64) -> Result<RunRow> {
    let id = i64::try_from(run).unwrap_or(i64::MAX);
    let row = db.query_row(&format!("{RUN} WHERE id = ?1"), [id], run_row).optional()?;
    row.ok_or(ProcedureError::NoRun { run })
}

/// The journal of `run`'s current epoch, by `n`.
///
/// # Errors
///
/// [`ProcedureError::NoRun`]; SQLite failures.
pub fn journal(db: &Connection, run: u64) -> Result<Vec<Call>> {
    let epoch = self::run(db, run)?.epoch;
    journal_at(db, run, epoch)
}

/// The journal of `run`'s `epoch`, by `n`: an earlier epoch's entries
/// stay after a restart (`on_lost = restart`). Empty for an epoch the run
/// has not reached.
///
/// # Errors
///
/// [`ProcedureError::NoRun`]; SQLite failures.
pub fn journal_at(db: &Connection, run: u64, epoch: u32) -> Result<Vec<Call>> {
    let fleet = |e: journal_rows::RunError| match e {
        journal_rows::RunError::Fleet(e) => ProcedureError::Fleet(e),
        other => ProcedureError::Fleet(FleetError::Storage { detail: other.to_string() }),
    };
    self::run(db, run)?;
    let entries = journal_rows::journal(db, RunId(run), epoch).map_err(fleet)?;
    Ok(entries
        .into_iter()
        .map(|e| {
            let (outcome, error_code, error) = match e.done.as_ref().map(|d| &d.outcome) {
                None => (None, None, None),
                Some(Outcome::Ok) => (Some("ok".to_owned()), None, None),
                Some(Outcome::Error { code, message }) => {
                    (Some("error".to_owned()), Some(code.clone()), Some(message.clone()))
                }
            };
            Call {
                n: e.n,
                kind: e.kind.as_str().to_owned(),
                state: e.state().to_owned(),
                result: e.done.as_ref().and_then(|d| d.result.clone()),
                ended_at: e.done.as_ref().map(|d| d.ended_at),
                name: e.name,
                args: e.args,
                outcome,
                error_code,
                error,
                pass: e.pass,
                tries: e.tries,
                started_at: e.started_at,
                copied_from: e.copied_from.map(|r| r.0),
            }
        })
        .collect())
}

/// The `vm.size` of `run`'s version: the size of each of its VMs.
///
/// # Errors
///
/// [`ProcedureError::NoRun`]; SQLite failures.
pub fn vm_size(db: &Connection, run: u64) -> Result<String> {
    let r = self::run(db, run)?;
    Ok(super::get(db, &r.procedure, r.version)?.meta.vm.size)
}

/// The passes of `run`, by number.
///
/// # Errors
///
/// [`ProcedureError::NoRun`]; SQLite failures.
pub fn passes(db: &Connection, run: u64) -> Result<Vec<PassRow>> {
    self::run(db, run)?;
    let mut stmt = db.prepare_cached(
        "SELECT pass, epoch, vm, runtime, created_at, first_seen, heartbeat, ended_at, end,
                vm_removed FROM run_passes WHERE run = ?1 ORDER BY pass",
    )?;
    let at = |r: &Row<'_>, i: usize| r.get::<_, Option<i64>>(i).map(|t| t.map(Timestamp));
    let rows = stmt.query_map([i64::try_from(run).unwrap_or(i64::MAX)], |r| {
        Ok(PassRow {
            pass: r.get(0)?,
            epoch: r.get(1)?,
            vm: r.get(2)?,
            runtime: r.get(3)?,
            created_at: Timestamp(r.get(4)?),
            first_seen: at(r, 5)?,
            heartbeat: at(r, 6)?,
            ended_at: at(r, 7)?,
            end: r.get(8)?,
            vm_removed: at(r, 9)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The meta fields that differ between two versions, as dotted paths
/// (`limits.timeout`, `trigger.schedule`); a list is one field.
#[must_use]
pub fn meta_fields(old: &Meta, new: &Meta) -> Vec<String> {
    let mut out = Vec::new();
    if let (Ok(old), Ok(new)) = (serde_json::to_value(old), serde_json::to_value(new)) {
        changed("", &old, &new, &mut out);
    }
    out
}

fn changed(path: &str, old: &Value, new: &Value, out: &mut Vec<String>) {
    match (old, new) {
        (Value::Object(before), Value::Object(after)) => {
            let mut keys: Vec<&String> = before.keys().chain(after.keys()).collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                let field = if path.is_empty() { key.clone() } else { format!("{path}.{key}") };
                let (was, is) = (before.get(key), after.get(key));
                changed(&field, was.unwrap_or(&Value::Null), is.unwrap_or(&Value::Null), out);
            }
        }
        _ if old != new => out.push(path.to_owned()),
        _ => {}
    }
}
