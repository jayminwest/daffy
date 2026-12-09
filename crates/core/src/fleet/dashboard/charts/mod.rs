//! The chart reads (`fleetd/dashboard.md`, "Charts"): the series a chart
//! and its page's table both read (invariant 14), each bounded: one row
//! per UTC day and series, or a capped list of steps. No writes.
//!
//! - [`Range`]: a page's `?days=<n|all>` (L14), and its [`Window`] of
//!   UTC [`Day`]s; `all` starts at the fleet's first event ([`first_event`]).
//! - [`model_days`]: model steps, calls, tokens by kind and cost per day
//!   from `model_calls`, of one path and its descendants or of the fleet;
//!   [`agent_days`]: the steps per day of every top-level path at once.
//! - [`events_days`], [`events_by_kind`], [`alerts_by_kind`],
//!   [`ack_times`]: `fleet_events` and `alert_acks`.
//! - [`inbox_days`] (one replica) and [`fleet_inbox_days`] (every
//!   agent's): `inbox_received` per day by source family, from the
//!   replica's `inbox` projection.
//! - [`request_bytes`] (the replica) and [`latency`] (`model_calls`):
//!   per model step, the last [`STEPS`] in the window.
//! - [`steps_by_model`] and [`last_calls`]: `model_calls` by model, and
//!   the Calls table's last calls.
//! - [`waiting_by_age`] (and [`fleet_waiting_by_age`]),
//!   [`wake_decisions`], [`arrivals`]: a replica's `inbox` projection and
//!   its `wake_decided` events.
//! - [`tool_steps`] (the replica's `steps`), [`gateway_calls`]
//!   (`gateway_calls`), [`steps_per_child`] (the Children table).
//! - [`lanes`], [`fleetd_lane`], [`fleet_timeline`]: the timelines'
//!   working spans, pauses, agentd down, the kill switch and marks.
//!
//! Every sum is SQL's `GROUP BY` over an index or a projection, so a read
//! never returns or walks the whole log, also for `all`.

mod events;
mod inbox;
#[cfg(test)]
mod inbox_tests;
mod model;
mod replica;
#[cfg(test)]
mod tests;
mod timeline;
#[cfg(test)]
mod timeline_tests;
mod tools;
#[cfg(test)]
mod tools_tests;

use std::fmt;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension as _, Params};

use crate::Timestamp;
use crate::fleet::{Result, supervision};

pub use events::{ack_times, alerts_by_kind, events_by_kind, events_days};
pub use inbox::{
    AgeBucket, WakeDecisions, arrivals, fleet_inbox_days, fleet_waiting_by_age, inbox_days,
    waiting_by_age, wake_decisions,
};
pub use model::{
    DayUsage, StepLatency, agent_days, last_calls, latency, model_days, steps_by_model,
};
pub use replica::{RequestBytes, StepBytes, model_steps, request_bytes};
pub use timeline::{
    FleetTimeline, FleetdLane, GAP_MS, Lanes, MARKS, Mark, SPANS, Span, fleet_timeline,
    fleetd_lane, lanes,
};
pub use tools::{CHILDREN, ChildSteps, gateway_calls, steps_per_child, tool_steps};

/// A day in ms.
pub const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The default range: the last 14 days (L14).
pub const DEFAULT_DAYS: u32 = 14;

/// The largest `?days=<n>`.
pub const MAX_DAYS: u32 = 90;

/// The longest window of `all`: ten years. An older first event (a clock
/// that was wrong) does not make a page of a million columns.
pub const MAX_ALL_DAYS: i64 = 3653;

/// The model steps a per-step series holds: the last ones in the window.
pub const STEPS: u32 = 500;

/// A page's chart range (`?days=<n>` or `?days=all`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    /// The last `n` UTC days, today included; 1 to [`MAX_DAYS`].
    Days(u32),
    /// From the day of the fleet's first event.
    All,
}

impl Default for Range {
    fn default() -> Self {
        Self::Days(DEFAULT_DAYS)
    }
}

impl Range {
    /// The range of a `days` query value. Never fails: no value or one
    /// that is no number is the default, a number is clamped to 1 to
    /// [`MAX_DAYS`].
    #[must_use]
    pub fn parse(days: Option<&str>) -> Self {
        match days.map(str::trim) {
            Some("all") => Self::All,
            Some(n) => n.parse::<u64>().map_or_else(
                |_| Self::default(),
                |n| Self::Days(u32::try_from(n.clamp(1, u64::from(MAX_DAYS))).unwrap_or(MAX_DAYS)),
            ),
            None => Self::default(),
        }
    }

    /// The query value: `14`, `all`.
    #[must_use]
    pub fn query(self) -> String {
        match self {
            Self::Days(n) => n.to_string(),
            Self::All => "all".to_owned(),
        }
    }

    /// The days of this range at `now`, to today. `first` is the time of
    /// the fleet's first event ([`first_event`]), where `all` starts;
    /// none, or one after `now`, is today.
    #[must_use]
    pub fn window(self, now: Timestamp, first: Option<Timestamp>) -> Window {
        let last = Day::of(now);
        let first = match self {
            Self::Days(n) => Day(last.0 - i64::from(n.clamp(1, MAX_DAYS)) + 1),
            Self::All => {
                let first = first.map_or(last, Day::of);
                Day(first.0.clamp(last.0 - MAX_ALL_DAYS + 1, last.0))
            }
        };
        Window { first, last }
    }
}

/// A UTC day: days since 1970-01-01.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Day(pub i64);

impl Day {
    /// The UTC day of `t`.
    #[must_use]
    pub fn of(t: Timestamp) -> Self {
        Self(t.as_millis().div_euclid(DAY_MS))
    }

    /// Its 00:00 UTC.
    #[must_use]
    pub fn start(self) -> Timestamp {
        Timestamp::from_millis(self.0.saturating_mul(DAY_MS))
    }
}

/// `2026-12-04`.
impl fmt::Display for Day {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match jiff::Timestamp::from_millisecond(self.start().as_millis()) {
            Ok(t) => write!(f, "{}", t.to_zoned(jiff::tz::TimeZone::UTC).strftime("%Y-%m-%d")),
            Err(_) => write!(f, "day {}", self.0),
        }
    }
}

/// The days of a chart, `first` to `last`, both included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub first: Day,
    pub last: Day,
}

impl Window {
    /// The number of days.
    #[must_use]
    pub fn len(self) -> usize {
        usize::try_from(self.last.0 - self.first.0 + 1).unwrap_or(0)
    }

    /// Never: a window holds at least today.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// Each day, in order.
    pub fn days(self) -> impl Iterator<Item = Day> {
        (self.first.0..=self.last.0).map(Day)
    }

    /// The index of `day` in [`Window::days`]; `None` outside.
    #[must_use]
    pub fn index(self, day: Day) -> Option<usize> {
        (self.first..=self.last)
            .contains(&day)
            .then(|| usize::try_from(day.0 - self.first.0).ok())?
    }

    /// 00:00 UTC of the first day: the SQL lower bound (inclusive).
    #[must_use]
    pub fn since(self) -> i64 {
        self.first.start().as_millis()
    }

    /// 00:00 UTC after the last day: the SQL upper bound (exclusive).
    #[must_use]
    pub fn until(self) -> i64 {
        Day(self.last.0 + 1).start().as_millis()
    }
}

/// One series of a stacked day chart: a value per day of the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Series {
    /// The entity (a source family, an actor family).
    pub name: String,
    /// `values[i]` is day `i` of the window.
    pub values: Vec<u64>,
}

impl Series {
    /// The sum over the window.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.values.iter().sum()
    }
}

/// Counts per day and entity: the values of a stacked columns chart and
/// of its detail table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaySeries {
    pub window: Window,
    /// By name. A name with no count in the window has no series.
    pub series: Vec<Series>,
}

impl DaySeries {
    /// No series: `None in range.`
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.series.is_empty()
    }

    /// The sum of every series, per day.
    #[must_use]
    pub fn totals(&self) -> Vec<u64> {
        let mut out = vec![0; self.window.len()];
        for s in &self.series {
            for (t, v) in out.iter_mut().zip(&s.values) {
                *t += v;
            }
        }
        out
    }

    /// Builds the series from `(day, name, count)` rows; a row outside
    /// the window is left out.
    pub(super) fn from_rows(
        window: Window,
        rows: impl IntoIterator<Item = (i64, String, u64)>,
    ) -> Self {
        let mut by: std::collections::BTreeMap<String, Vec<u64>> =
            std::collections::BTreeMap::new();
        for (day, name, n) in rows {
            let Some(i) = window.index(Day(day)) else { continue };
            by.entry(name).or_insert_with(|| vec![0; window.len()])[i] += n;
        }
        Self {
            window,
            series: by.into_iter().map(|(name, values)| Series { name, values }).collect(),
        }
    }
}

/// A duration bucket: the values under `under_ms` and at or over the
/// bucket before. The last has no bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bucket {
    /// `< 1m`, `1m-10m`, ...: the column's x label.
    pub label: &'static str,
    pub under_ms: Option<i64>,
    pub count: u64,
}

/// The bounds of a set of buckets, in order; the last is `None`.
type Edges = [(&'static str, Option<i64>)];

/// Minutes to days: time to ack, waiting by age.
const MINUTES: [(&str, Option<i64>); 6] = [
    ("< 1m", Some(60_000)),
    ("1m-10m", Some(600_000)),
    ("10m-1h", Some(3_600_000)),
    ("1h-6h", Some(21_600_000)),
    ("6h-1d", Some(DAY_MS)),
    ("1d+", None),
];

/// SQL: the index in `edges` of the ms value `expr`; a value under 0 (a
/// clock that went back) is the first.
fn bucket_of(expr: &str, edges: &Edges) -> String {
    let whens: String = edges
        .iter()
        .enumerate()
        .filter_map(|(i, (_, under))| under.map(|u| format!(" WHEN {expr} < {u} THEN {i}")))
        .collect();
    format!("CASE{whens} ELSE {} END", edges.len().saturating_sub(1))
}

/// Every bucket of `edges`, zero when none, with the counts of `sql`'s
/// `(index, count)` rows.
fn bucketed(
    db: &Connection,
    sql: &str,
    p: impl Params,
    edges: &Edges,
) -> rusqlite::Result<Vec<Bucket>> {
    let mut out: Vec<Bucket> =
        edges.iter().map(|&(label, under_ms)| Bucket { label, under_ms, count: 0 }).collect();
    let mut stmt = db.prepare_cached(sql)?;
    let mut rows = stmt.query(p)?;
    while let Some(r) = rows.next()? {
        let i = usize::try_from(r.get::<_, i64>(0)?).unwrap_or(0).min(out.len() - 1);
        out[i].count += count(r.get(1)?);
    }
    Ok(out)
}

/// Counts of one name, ok and failed: a row of a ranked bars chart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ranked {
    /// The model, the tool.
    pub name: String,
    pub ok: u64,
    pub failed: u64,
}

impl Ranked {
    /// Ok and failed.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.ok + self.failed
    }
}

/// The `(name, total, ok)` rows of `sql`, largest first (the order of
/// `sql`).
fn ranked(db: &Connection, sql: &str, p: impl Params) -> rusqlite::Result<Vec<Ranked>> {
    let mut stmt = db.prepare_cached(sql)?;
    let rows = stmt.query_map(p, |r| {
        let (total, ok) = (count(r.get(1)?), count(r.get(2)?));
        Ok(Ranked { name: r.get(0)?, ok, failed: total.saturating_sub(ok) })
    })?;
    rows.collect()
}

/// Calls `f` with each agent of `db` (`fleet.db`) and a read-only
/// connection to its replica under fleetd's data directory `data`. An
/// agent with no replica yet is left out.
fn each_replica(
    db: &Connection,
    data: &Path,
    mut f: impl FnMut(String, &Connection) -> Result<()>,
) -> Result<()> {
    for agent in supervision::agents(db)? {
        let Some(conn) = super::read_only(&crate::replica::file(data, &agent))? else { continue };
        f(agent, &conn)?;
    }
    Ok(())
}

/// The time of the fleet's first event, where `all` starts.
///
/// # Errors
///
/// SQLite failures.
pub fn first_event(db: &Connection) -> rusqlite::Result<Option<Timestamp>> {
    let ts: Option<i64> =
        db.query_row("SELECT MIN(ts) FROM fleet_events", [], |r| r.get(0)).optional()?.flatten();
    Ok(ts.map(Timestamp::from_millis))
}

/// SQL: the UTC day of the ms column `col`.
fn day_of(col: &str) -> String {
    format!("({col} / {DAY_MS})")
}

/// SQL: the part of the text column `col` before its first `:`.
fn family_of(col: &str) -> String {
    format!(
        "CASE WHEN instr({col}, ':') > 0 THEN substr({col}, 1, instr({col}, ':') - 1) ELSE {col} END"
    )
}

/// A count from SQLite, never negative.
fn count(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}
