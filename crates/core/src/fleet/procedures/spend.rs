//! The reads of a run's page that are not the journal
//! (`fleetd/procedures.md`, "Dashboard"): what the model proxy recorded
//! for a run's paths and a procedure's runs (`model_calls` rows of
//! `run-<id>`, `run-<id>/c<n>-<k>` and `run-<id>/e<epoch>-c<n>-<k>`,
//! `fleetd/model-proxy.md`). `runs.cost_micros` is the budgets' own sum
//! (daffy-5e2558); these sums are the proxy's rows, read as they are.

use std::collections::BTreeMap;

use rusqlite::{Connection, params};

use super::ProcedureError;
use crate::Timestamp;

type Result<T> = std::result::Result<T, ProcedureError>;

/// The cost in micros of each path of `run` that has `model_calls` rows:
/// `run-<id>` (the script's own, none today) and each agent call's
/// `run-<id>/c<n>-<k>`, all time.
///
/// # Errors
///
/// SQLite failures, among them no `model_calls` table.
pub fn run_costs(db: &Connection, run: u64) -> Result<BTreeMap<String, u64>> {
    let path = format!("run-{run}");
    let mut stmt = db.prepare_cached(
        "SELECT agent, COALESCE(SUM(cost_micros), 0) FROM model_calls
         WHERE agent = ?1 OR (agent >= ?1 || '/' AND agent < ?1 || '0') GROUP BY agent",
    )?;
    let rows = stmt.query_map([path], |r| {
        Ok((r.get::<_, String>(0)?, u64::try_from(r.get::<_, i64>(1)?).unwrap_or(0)))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The cost in micros of the model calls of `procedure`'s runs that
/// started after `since`.
///
/// # Errors
///
/// SQLite failures, among them no `model_calls` table.
pub fn cost_since(db: &Connection, procedure: &str, since: Timestamp) -> Result<u64> {
    let sum: i64 = db.query_row(
        "SELECT COALESCE(SUM(m.cost_micros), 0) FROM model_calls m JOIN runs r
           ON m.agent = 'run-' || r.id
           OR (m.agent >= 'run-' || r.id || '/' AND m.agent < 'run-' || r.id || '0')
         WHERE r.procedure = ?1 AND m.started_at > ?2",
        params![procedure, since.as_millis()],
        |r| r.get(0),
    )?;
    Ok(u64::try_from(sum).unwrap_or(0))
}
