//! The Tools page's reads (`fleetd/dashboard.md`, "Tools page"): the
//! steps in flight, the background jobs, the tools the subject has, and its
//! recent tool steps.

use std::collections::BTreeMap;
use std::time::Duration;

use rusqlite::{Connection, params};
use serde_json::Value as Json;

use super::{Subject, ViewError, count};
use crate::control::WireEvent;
use crate::definition::Definition;
use crate::fleet::gateway::grants;
use crate::log::{EventKind, Store, read_on};
use crate::timefmt::Zone;
use crate::{Seq, Timestamp, background, logline, proxy};

/// The recent tool steps the page lists.
const RECENT: u32 = 50;

/// The Tools page's data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolsView {
    /// Each step with `step_started` and no `step_completed`.
    pub in_flight: Vec<InFlight>,
    /// Each background job that runs.
    pub background: Vec<Job>,
    /// `tools.background.max_runtime`.
    pub max_runtime: Duration,
    /// `tools.enabled`.
    pub enabled: Vec<String>,
    /// The first line of each tool's description, by name, from the tools
    /// array of the prefix at the head: the array the model has. Empty
    /// before the first compaction.
    pub descriptions: BTreeMap<String, String>,
    /// The gateway grants of the subject's agent (A9).
    pub grants: u64,
    /// The last tool steps, newest first.
    pub recent: Vec<ToolStep>,
    /// The tool steps of the last 24 h by outcome (`ok`, `error`, ...).
    pub day: BTreeMap<String, u64>,
}

/// A step in flight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InFlight {
    pub step_id: Seq,
    /// The tool; `None` for a model step.
    pub tool: Option<String>,
    pub attempt: u32,
    pub started: Timestamp,
    /// The logline detail of its `step_started`.
    pub detail: String,
}

/// A background job that runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub step_id: Seq,
    pub started: Timestamp,
    /// Its start step's `command`.
    pub command: String,
}

/// A tool step that completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolStep {
    pub step_id: Seq,
    pub tool: String,
    pub outcome: String,
    pub started: Timestamp,
    pub duration_ms: Option<u64>,
    /// The logline detail of its `step_started`: the command, the path.
    pub detail: String,
}

/// The Tools page of `subject`: its replica `store`, `fleet.db` (the
/// grants), its definition and the time.
///
/// # Errors
///
/// SQLite failures; an event this binary cannot read.
pub fn tools_view(
    store: &Store,
    db: &Connection,
    subject: &Subject,
    def: &Definition,
    now: Timestamp,
) -> Result<ToolsView, ViewError> {
    let r = store.db();
    let path = subject.path().to_string();
    let mut jobs = Vec::new();
    for job in background::running(store)? {
        let at = i64::try_from(job.step_id.get()).unwrap_or(i64::MAX);
        let command = started(r, at)?
            .and_then(|s| s.input.get("command").and_then(|c| c.as_str()).map(str::to_owned))
            .unwrap_or_default();
        jobs.push(Job { step_id: job.step_id, started: job.started_at, command });
    }
    Ok(ToolsView {
        in_flight: in_flight(r)?,
        background: jobs,
        max_runtime: def.tools.background.max_runtime,
        enabled: def.tools.enabled.clone(),
        descriptions: descriptions(store)?,
        grants: grants::rows(db, grants::grantee(&path))?.len() as u64,
        recent: recent(r)?,
        day: day(r, now.as_millis() - proxy::DAY_MS)?,
    })
}

fn descriptions(store: &Store) -> Result<BTreeMap<String, String>, ViewError> {
    let Some(prefix) = super::model::head_prefix(store)? else { return Ok(BTreeMap::new()) };
    let tools: Vec<Json> = serde_json::from_str(&prefix.tools).unwrap_or_default();
    let first = |t: &Json| -> Option<(String, String)> {
        let name = t.get("name")?.as_str()?.to_owned();
        let text = t.get("description")?.as_str()?;
        Some((name, text.lines().next().unwrap_or_default().to_owned()))
    };
    Ok(tools.iter().filter_map(first).collect())
}

fn started(
    db: &Connection,
    seq: i64,
) -> Result<Option<crate::log::payloads::StepStarted>, ViewError> {
    Ok(read_on(db, seq, seq)?.into_iter().find_map(|e| match e.kind {
        EventKind::StepStarted(s) => Some(s),
        _ => None,
    }))
}

fn in_flight(db: &Connection) -> Result<Vec<InFlight>, ViewError> {
    let rows: Vec<(i64, i64, Option<String>, i64)> = {
        let mut stmt = db.prepare(
            "SELECT step_id, started_seq, tool, attempt FROM steps
             WHERE completed_seq IS NULL ORDER BY step_id",
        )?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    let mut out = Vec::with_capacity(rows.len());
    for (step_id, seq, tool, attempt) in rows {
        let Some(e) = read_on(db, seq, seq)?.pop() else { continue };
        out.push(InFlight {
            step_id: Seq(count(step_id)),
            tool,
            attempt: u32::try_from(attempt).unwrap_or(0),
            started: e.ts,
            detail: logline::agent(&WireEvent::of(&e), &Zone::utc()).detail,
        });
    }
    Ok(out)
}

fn recent(db: &Connection) -> Result<Vec<ToolStep>, ViewError> {
    let mut stmt = db.prepare(
        "SELECT s.step_id, s.tool, s.outcome, b.ts, json_extract(c.payload, '$.duration_ms')
         FROM steps s JOIN events b ON b.seq = s.step_id JOIN events c ON c.seq = s.completed_seq
         WHERE s.tool IS NOT NULL ORDER BY s.step_id DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map(params![RECENT], |r| {
        Ok(ToolStep {
            step_id: Seq(count(r.get(0)?)),
            tool: r.get(1)?,
            outcome: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            started: Timestamp(r.get(3)?),
            duration_ms: r.get::<_, Option<i64>>(4)?.map(count),
            detail: String::new(),
        })
    })?;
    let mut out = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    for step in &mut out {
        let at = i64::try_from(step.step_id.get()).unwrap_or(i64::MAX);
        if let Some(e) = read_on(db, at, at)?.pop() {
            step.detail = logline::agent(&WireEvent::of(&e), &Zone::utc()).detail;
        }
    }
    Ok(out)
}

fn day(db: &Connection, since: i64) -> rusqlite::Result<BTreeMap<String, u64>> {
    let mut stmt = db.prepare(
        "SELECT COALESCE(s.outcome, ''), COUNT(*) FROM steps s JOIN events b ON b.seq = s.step_id
         WHERE s.tool IS NOT NULL AND s.completed_seq IS NOT NULL AND b.ts > ?1
         GROUP BY s.outcome",
    )?;
    let rows = stmt.query_map([since], |r| Ok((r.get::<_, String>(0)?, count(r.get(1)?))))?;
    rows.collect()
}

#[cfg(test)]
#[path = "tools_tests.rs"]
mod tests;
