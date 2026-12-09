//! The timelines' reads: a replica's lanes (working spans, pauses,
//! agentd down, marks) for the Harness page and the Overview, and the
//! Fleet page's lane an agent plus fleetd's (the kill switch, fleetd
//! starts, alerts).

use std::path::Path;

use rusqlite::{Connection, OptionalExtension as _, params};

use super::{Window, count, each_replica};
use crate::fleet::Result;
use crate::{Seq, Timestamp};

/// A working span is a run of model steps with no gap longer than this.
pub const GAP_MS: i64 = 2 * 60 * 1000;

/// The spans a lane holds: the last ones of the window.
pub const SPANS: usize = 1000;

/// The marks a lane holds: the last ones of the window.
pub const MARKS: u32 = 1000;

/// The replica events a Harness timeline marks, each a lane of its own.
const REPLICA_MARKS: &str = "'agentd_started', 'definition_loaded', 'compaction_completed',
    'alert_raised', 'subsession_started', 'subagent_started'";

/// The fleet events fleetd's lane marks.
const FLEETD_MARKS: &str = "'fleetd_started', 'alert'";

/// A time span of a lane, clipped to the window and to now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: Timestamp,
    pub end: Timestamp,
}

/// An event a timeline marks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    /// The event kind: `agentd_started`, `alert`, ...
    pub kind: String,
    pub ts: Timestamp,
    /// Its seq in its log (the replica's, or `fleet_events`), for its link.
    pub seq: Seq,
}

/// The lanes of one replica, in time order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lanes {
    /// Working spans ([`GAP_MS`]): from a model step's start to the
    /// completion of the last step of the run (its start while in flight).
    pub working: Vec<Span>,
    /// From an `agent_paused` to the next `agent_resumed`, or to now.
    pub paused: Vec<Span>,
    /// Before each `agentd_started`: its `down_ms`, the time agentd was
    /// down. A down that has no start yet is fleetd's status, not here.
    pub down: Vec<Span>,
    /// `agentd_started`, `definition_loaded`, `compaction_completed`,
    /// `alert_raised`, `subsession_started`, `subagent_started`.
    pub marks: Vec<Mark>,
}

/// fleetd's lane on the Fleet page's timeline.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FleetdLane {
    /// From a `kill_switch_set` to the next `kill_switch_cleared`, or now.
    pub kill_switch: Vec<Span>,
    /// `fleetd_started` and `alert`.
    pub marks: Vec<Mark>,
}

/// The Fleet page's timeline: a lane an agent, by name, and fleetd's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FleetTimeline {
    pub agents: Vec<(String, Lanes)>,
    pub fleetd: FleetdLane,
}

/// The bounds of the lanes: the window, to now at most.
fn bounds(window: Window, now: Timestamp) -> (i64, i64) {
    (window.since(), window.until().min(now.as_millis()))
}

/// The lanes of the replica `db` in `window` at `now` ([`Lanes`]), from
/// its events by the `events_kind` index and its `steps` projection.
///
/// # Errors
///
/// SQLite failures.
pub fn lanes(db: &Connection, window: Window, now: Timestamp) -> rusqlite::Result<Lanes> {
    let (lo, hi) = bounds(window, now);
    if hi <= lo {
        return Ok(Lanes::default());
    }
    Ok(Lanes {
        working: working(db, lo, hi)?,
        paused: toggled(db, "events", ("agent_paused", "agent_resumed"), lo, hi)?,
        down: down(db, lo, hi)?,
        marks: marks(db, "events", REPLICA_MARKS, lo, hi)?,
    })
}

/// fleetd's lane of `db` (`fleet.db`) in `window` at `now`
/// ([`FleetdLane`]), by the `fleet_events_ts` index.
///
/// # Errors
///
/// SQLite failures.
pub fn fleetd_lane(
    db: &Connection,
    window: Window,
    now: Timestamp,
) -> rusqlite::Result<FleetdLane> {
    let (lo, hi) = bounds(window, now);
    if hi <= lo {
        return Ok(FleetdLane::default());
    }
    Ok(FleetdLane {
        kill_switch: toggled(
            db,
            "fleet_events",
            ("kill_switch_set", "kill_switch_cleared"),
            lo,
            hi,
        )?,
        marks: marks(db, "fleet_events", FLEETD_MARKS, lo, hi)?,
    })
}

/// The Fleet page's timeline: [`lanes`] of each agent of `db`
/// (`fleet.db`) with a replica under fleetd's data directory `data`, and
/// [`fleetd_lane`].
///
/// # Errors
///
/// SQLite failures of `fleet.db` or of a replica.
pub fn fleet_timeline(
    db: &Connection,
    data: &Path,
    window: Window,
    now: Timestamp,
) -> Result<FleetTimeline> {
    let mut agents = Vec::new();
    each_replica(db, data, |agent, conn| {
        agents.push((agent, lanes(conn, window, now)?));
        Ok(())
    })?;
    Ok(FleetTimeline { agents, fleetd: fleetd_lane(db, window, now)? })
}

fn span(start: i64, end: i64) -> Span {
    Span { start: Timestamp::from_millis(start), end: Timestamp::from_millis(end) }
}

/// Keeps the last [`SPANS`].
fn last(mut spans: Vec<Span>) -> Vec<Span> {
    let skip = spans.len().saturating_sub(SPANS);
    spans.drain(..skip);
    spans
}

fn working(db: &Connection, lo: i64, hi: i64) -> rusqlite::Result<Vec<Span>> {
    let mut stmt = db.prepare_cached(
        "SELECT b.ts, c.ts FROM events b
         LEFT JOIN steps s ON s.step_id = COALESCE(b.step_id, b.seq)
         LEFT JOIN events c ON c.seq = s.completed_seq
         WHERE b.kind = 'step_started' AND b.ts >= ?1 AND b.ts < ?2
           AND json_extract(b.payload, '$.kind.type') = 'model'
         ORDER BY b.seq",
    )?;
    let mut out: Vec<Span> = Vec::new();
    let mut rows = stmt.query(params![lo, hi])?;
    while let Some(r) = rows.next()? {
        let start: i64 = r.get(0)?;
        let end = r.get::<_, Option<i64>>(1)?.unwrap_or(start).clamp(start, hi);
        match out.last_mut() {
            Some(s) if start - s.end.as_millis() <= GAP_MS => {
                s.end = Timestamp::from_millis(end.max(s.end.as_millis()));
            }
            _ => out.push(span(start, end)),
        }
    }
    Ok(last(out))
}

/// The spans from each `on` event of `table` to the next `off`, or to
/// `hi`; one in force at `lo` starts there.
fn toggled(
    db: &Connection,
    table: &str,
    (on, off): (&str, &str),
    lo: i64,
    hi: i64,
) -> rusqlite::Result<Vec<Span>> {
    let before: Option<String> = db
        .prepare_cached(&format!(
            "SELECT kind FROM {table} WHERE kind IN (?1, ?2) AND ts < ?3 ORDER BY seq DESC LIMIT 1"
        ))?
        .query_row(params![on, off, lo], |r| r.get(0))
        .optional()?;
    let mut open = (before.as_deref() == Some(on)).then_some(lo);
    let mut out = Vec::new();
    let mut stmt = db.prepare_cached(&format!(
        "SELECT kind = ?1, ts FROM {table} WHERE kind IN (?1, ?2) AND ts >= ?3 AND ts < ?4
         ORDER BY seq"
    ))?;
    let mut rows = stmt.query(params![on, off, lo, hi])?;
    while let Some(r) = rows.next()? {
        let (is_on, ts): (bool, i64) = (r.get(0)?, r.get(1)?);
        match (is_on, open) {
            (true, None) => open = Some(ts),
            (false, Some(start)) => {
                out.push(span(start, ts));
                open = None;
            }
            _ => {}
        }
    }
    out.extend(open.map(|start| span(start, hi)));
    Ok(last(out))
}

fn down(db: &Connection, lo: i64, hi: i64) -> rusqlite::Result<Vec<Span>> {
    let mut stmt = db.prepare_cached(
        "SELECT ts, COALESCE(json_extract(payload, '$.down_ms'), 0) FROM events
         WHERE kind = 'agentd_started' AND ts >= ?1 AND ts < ?2 ORDER BY seq",
    )?;
    let rows = stmt.query_map(params![lo, hi], |r| {
        let (ts, ms): (i64, i64) = (r.get(0)?, r.get(1)?);
        Ok((ts, ms))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (ts, ms) = row?;
        if ms > 0 {
            out.push(span(ts.saturating_sub(ms).max(lo), ts));
        }
    }
    Ok(last(out))
}

/// The events of `table` of the kinds `kinds` (an SQL list) in the
/// bounds, the last [`MARKS`], in order.
fn marks(
    db: &Connection,
    table: &str,
    kinds: &str,
    lo: i64,
    hi: i64,
) -> rusqlite::Result<Vec<Mark>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT kind, ts, seq FROM {table} WHERE kind IN ({kinds}) AND ts >= ?1 AND ts < ?2
         ORDER BY seq DESC LIMIT ?3"
    ))?;
    let rows = stmt.query_map(params![lo, hi, MARKS], |r| {
        Ok(Mark {
            kind: r.get(0)?,
            ts: Timestamp::from_millis(r.get(1)?),
            seq: Seq(count(r.get(2)?)),
        })
    })?;
    let mut out = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    out.reverse();
    Ok(out)
}

impl Span {
    /// Its length in ms.
    #[must_use]
    pub fn ms(&self) -> u64 {
        count(self.end.as_millis() - self.start.as_millis())
    }
}
