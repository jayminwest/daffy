//! The model chart reads: `model_calls` per UTC day, and per call.

use rusqlite::{Connection, params};

use super::{DaySeries, Ranked, STEPS, Window, count, day_of, ranked};
use crate::fleet::dashboard::Call;
use crate::{Seq, Timestamp};

/// SQL: the rows of `?3` (a path) and its descendants, or every row for
/// NULL: the range of [`crate::proxy::calls`] that keeps the index.
const OF: &str = "(?3 IS NULL OR agent = ?3 OR (agent >= ?3 || '/' AND agent < ?3 || '0'))";

/// One UTC day of `model_calls`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DayUsage {
    /// Model steps: distinct `(agent, step_id)`. A retried call is one step.
    pub steps: u64,
    pub calls: u64,
    /// Calls refused by the proxy or answered with a status not 2xx.
    pub failed: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost_micros: u64,
}

impl DayUsage {
    /// Every token kind.
    #[must_use]
    pub fn tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens + self.cache_read + self.cache_write
    }
}

/// The `model_calls` of `path` and its descendants (`None`: the whole
/// fleet, procedure runs too) per day of `window`: one [`DayUsage`] per
/// day, zero on a day with no call.
///
/// # Errors
///
/// SQLite failures.
pub fn model_days(
    db: &Connection,
    path: Option<&str>,
    window: Window,
) -> rusqlite::Result<Vec<DayUsage>> {
    let sql = format!(
        "SELECT {day}, COUNT(DISTINCT agent || ' ' || step_id), COUNT(*),
                COALESCE(SUM(refused IS NOT NULL OR status < 200 OR status >= 300), 0),
                COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0),
                COALESCE(SUM(cache_read), 0), COALESCE(SUM(cache_write), 0),
                COALESCE(SUM(cost_micros), 0)
         FROM model_calls WHERE started_at >= ?1 AND started_at < ?2 AND {OF}
         GROUP BY 1",
        day = day_of("started_at"),
    );
    let mut out = vec![DayUsage::default(); window.len()];
    let mut stmt = db.prepare_cached(&sql)?;
    let mut rows = stmt.query(params![window.since(), window.until(), path])?;
    while let Some(r) = rows.next()? {
        let Some(i) = window.index(super::Day(r.get(0)?)) else { continue };
        out[i] = DayUsage {
            steps: count(r.get(1)?),
            calls: count(r.get(2)?),
            failed: count(r.get(3)?),
            input_tokens: count(r.get(4)?),
            output_tokens: count(r.get(5)?),
            cache_read: count(r.get(6)?),
            cache_write: count(r.get(7)?),
            cost_micros: count(r.get(8)?),
        };
    }
    Ok(out)
}

/// The model steps of `window` per day, a series per top-level path (an
/// agent with its descendants; a procedure run is `run-<id>`): the Fleet
/// page's "Model steps by agent and day" and its agents table's
/// `Steps / day`, in one read. A series's day is [`model_days`]'s
/// `steps` of that path on that day; a path with no step has no series.
///
/// # Errors
///
/// SQLite failures.
pub fn agent_days(db: &Connection, window: Window) -> rusqlite::Result<DaySeries> {
    let sql = format!(
        "SELECT {day}, {top}, COUNT(DISTINCT agent || ' ' || step_id)
         FROM model_calls WHERE started_at >= ?1 AND started_at < ?2 GROUP BY 1, 2",
        day = day_of("started_at"),
        top = "CASE WHEN instr(agent, '/') > 0 THEN substr(agent, 1, instr(agent, '/') - 1) \
               ELSE agent END",
    );
    let mut stmt = db.prepare_cached(&sql)?;
    let rows = stmt.query_map(params![window.since(), window.until()], |r| {
        Ok((r.get(0)?, r.get(1)?, count(r.get(2)?)))
    })?;
    Ok(DaySeries::from_rows(window, rows.collect::<rusqlite::Result<Vec<_>>>()?))
}

/// One finished call: the Model page's seconds against output tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepLatency {
    pub step_id: Seq,
    pub started_at: Timestamp,
    pub model: String,
    pub duration_ms: u64,
    pub output_tokens: u64,
}

/// The finished calls of `path` itself (not its descendants') in
/// `window`, the last [`STEPS`], in the order they started. A call still
/// running, refused or with no usage has no point.
///
/// # Errors
///
/// SQLite failures.
pub fn latency(db: &Connection, path: &str, window: Window) -> rusqlite::Result<Vec<StepLatency>> {
    let mut stmt = db.prepare_cached(
        "SELECT step_id, started_at, model, duration_ms, output_tokens FROM model_calls
         WHERE agent = ?3 AND started_at >= ?1 AND started_at < ?2
           AND duration_ms IS NOT NULL AND output_tokens IS NOT NULL
         ORDER BY started_at DESC, id DESC LIMIT ?4",
    )?;
    let rows = stmt.query_map(params![window.since(), window.until(), path, STEPS], |r| {
        Ok(StepLatency {
            step_id: Seq(count(r.get(0)?)),
            started_at: Timestamp::from_millis(r.get(1)?),
            model: r.get(2)?,
            duration_ms: count(r.get(3)?),
            output_tokens: count(r.get(4)?),
        })
    })?;
    let mut out = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    out.reverse();
    Ok(out)
}

/// The model steps of `path` itself in `window` by model, ok and failed,
/// most steps first (then by model). A step fails when none of its calls
/// got a 2xx (each was refused or answered with another status); a call
/// still running counts for nothing. A step retried on another model
/// counts under each. A request whose body named no model (`model`
/// empty, refused before any model ran) is no model's step: not counted.
///
/// # Errors
///
/// SQLite failures.
pub fn steps_by_model(
    db: &Connection,
    path: &str,
    window: Window,
) -> rusqlite::Result<Vec<Ranked>> {
    ranked(
        db,
        "SELECT model, COUNT(*), COALESCE(SUM(ok), 0) FROM (
           SELECT model, step_id, MAX(refused IS NULL AND status >= 200 AND status < 300) AS ok
           FROM model_calls WHERE agent = ?3 AND started_at >= ?1 AND started_at < ?2
             AND (refused IS NOT NULL OR status IS NOT NULL) AND model <> ''
           GROUP BY step_id, model)
         GROUP BY model ORDER BY 2 DESC, 1",
        params![window.since(), window.until(), path],
    )
}

/// The Model page's Calls table, oldest first: the last 50 calls of
/// `path` itself, the values of "Last 50 model calls" and of the
/// Overview's "Cost per call, last 50". The range does not apply.
///
/// # Errors
///
/// SQLite failures.
pub fn last_calls(db: &Connection, path: &str) -> rusqlite::Result<Vec<Call>> {
    let mut calls = crate::fleet::dashboard::model::calls(db, path)?;
    calls.reverse();
    Ok(calls)
}

impl Call {
    /// Refused by the proxy, or answered with a status not 2xx: the mark
    /// under a call. A call still running has not failed.
    #[must_use]
    pub fn failed(&self) -> bool {
        self.refused.is_some() || self.status.is_some_and(|s| !(200..300).contains(&s))
    }
}
