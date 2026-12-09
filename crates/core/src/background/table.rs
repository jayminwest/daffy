//! The `background_jobs` projection: one row per background start step. A
//! tool `step_started` whose input has `background: true` adds the row (its
//! first attempt's time is the job's start), a `step_completed{Ok}` marks
//! the job started (any other outcome: no job will run), and the
//! `tool:<step_id>` item marks it done.

use std::collections::BTreeSet;

use rusqlite::{Connection, params};

use crate::log::payloads::{Outcome, StepKind};
use crate::log::{Event, EventKind, LogError, Projection, Result, Store};
use crate::{Seq, Timestamp};

/// The table's name.
pub const TABLE: &str = "background_jobs";

/// The `background_jobs` projection. Built in to every store.
#[derive(Debug, Default, Clone, Copy)]
pub struct JobsTable;

/// A job that started and has no result item yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Job {
    pub step_id: Seq,
    /// When its start step first started.
    pub started_at: Timestamp,
}

fn seq(n: Seq) -> Result<i64> {
    i64::try_from(n.get())
        .map_err(|_| LogError::Storage { detail: format!("seq {n} is out of range") })
}

impl Projection for JobsTable {
    fn name(&self) -> &'static str {
        TABLE
    }

    fn version(&self) -> u32 {
        2
    }

    fn tables(&self) -> &'static [&'static str] {
        &[TABLE]
    }

    fn schema(&self) -> &'static str {
        "CREATE TABLE background_jobs (
  step_id    INTEGER PRIMARY KEY,
  started_at INTEGER NOT NULL,
  started    INTEGER NOT NULL DEFAULT 0,
  completed  INTEGER NOT NULL DEFAULT 0,
  item       INTEGER
);"
    }

    fn apply(&self, db: &Connection, event: &Event) -> Result<()> {
        match &event.kind {
            EventKind::StepStarted(s)
                if matches!(s.kind, StepKind::Tool { .. })
                    && s.input.get("background") == Some(&serde_json::Value::Bool(true)) =>
            {
                let Some(id) = event.step_id else { return Ok(()) };
                db.prepare_cached(
                    "INSERT OR IGNORE INTO background_jobs (step_id, started_at) VALUES (?1, ?2)",
                )?
                .execute(params![seq(id)?, event.ts.0])?;
            }
            EventKind::StepCompleted(c) => {
                let Some(id) = event.step_id else { return Ok(()) };
                db.prepare_cached(
                    "UPDATE background_jobs SET started = ?2, completed = 1 WHERE step_id = ?1",
                )?
                .execute(params![seq(id)?, c.outcome == Outcome::Ok])?;
            }
            EventKind::InboxReceived(item) if item.source.family() == "tool" => {
                let Some(id) = item.source.detail().and_then(|d| d.parse::<u64>().ok()) else {
                    return Ok(());
                };
                db.prepare_cached("UPDATE background_jobs SET item = ?2 WHERE step_id = ?1")?
                    .execute(params![seq(Seq(id))?, seq(event.seq)?])?;
            }
            _ => {}
        }
        Ok(())
    }
}

/// The jobs that started and have no result item, in `step_id` order.
///
/// # Errors
///
/// SQLite failures.
pub fn running(store: &Store) -> Result<Vec<Job>> {
    let mut stmt = store.db().prepare_cached(
        "SELECT step_id, started_at FROM background_jobs
         WHERE started = 1 AND item IS NULL ORDER BY step_id",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (id, at) = row?;
        out.push(Job { step_id: Seq(u64::try_from(id).unwrap_or(0)), started_at: Timestamp(at) });
    }
    Ok(out)
}

/// The jobs of `ids` whose result item is in the log.
///
/// # Errors
///
/// SQLite failures.
pub fn ended(store: &Store, ids: &BTreeSet<Seq>) -> Result<Vec<Seq>> {
    of(store, ids, "SELECT 1 FROM background_jobs WHERE step_id = ?1 AND item IS NOT NULL")
}

/// The jobs of `ids` whose start step completed with an outcome other than
/// `Ok` (poisoned, interrupted, an error): no job runs, and no item will
/// come for it.
///
/// # Errors
///
/// SQLite failures.
pub fn not_started(store: &Store, ids: &BTreeSet<Seq>) -> Result<Vec<Seq>> {
    of(store, ids, "SELECT 1 FROM background_jobs WHERE step_id = ?1 AND completed AND NOT started")
}

/// The ids of `ids` that have a row for which `sql` (over `?1`) gives one.
fn of(store: &Store, ids: &BTreeSet<Seq>, sql: &str) -> Result<Vec<Seq>> {
    let mut stmt = store.db().prepare_cached(sql)?;
    let mut out = Vec::new();
    for &id in ids {
        if stmt.exists([seq(id)?])? {
            out.push(id);
        }
    }
    Ok(out)
}
