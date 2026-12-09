//! The chart rows of the fleet's pages (`fleetd/dashboard.md`, "Charts"):
//! `/`, `/alerts`, `/inbox` and `/events`, each its range line and its
//! row above the page's list. The values are the core's chart reads
//! (`fleet::dashboard::charts`); the markup is the `ui::chart` builders'.
//!
//! - [`Ranged`]: a page's `?days=` and its window of UTC days.
//! - [`fleet`]: the agents' model steps per day (the heatmap and the
//!   agents table's `Steps / day`, one read), tokens and cost per day,
//!   and the timeline: a lane an agent, fleetd's last. An agentd down now
//!   (no `agentd_started` yet) is fleetd's status: a span from its last
//!   contact.
//! - [`alerts`], [`inbox`], [`events`]: the other pages' rows.
//! - [`overview`]: the Overview's small chart a primitive cell.
//! - [`primitive`]: the range line and rows of a primitive page, an
//!   agent's or a child's, each page's rows in its module: [`context`],
//!   [`model`], [`trigger`], [`tools`], [`harness`]; and [`children`],
//!   the Children page's one chart, which no range changes.

use daffy_core::Timestamp;
use daffy_core::children::Kind;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::dashboard::Subject;
use daffy_core::fleet::dashboard::charts::{self, DaySeries, Range, Window};
use daffy_core::fleet::supervision::Status;
use rusqlite::Connection;

use super::heads::Tab;

use super::ui::Html;
use super::ui::chart::bars::Bars;
use super::ui::chart::columns::Columns;
use super::ui::chart::heat::Heat;
use super::ui::chart::range::range_line;
use super::ui::chart::spark::spark;
use super::ui::chart::timeline::{Mark, Shape, Timeline};
use super::ui::chart::{Ent, Family, Frame, Series, Unit, num, row};
use super::views::FleetView;
use super::who;
use crate::Fleet;
use crate::fleet::error_body;

pub(super) mod children;
pub(super) mod context;
pub(super) mod harness;
pub(super) mod model;
pub(super) mod overview;
pub(super) mod tools;
pub(super) mod trigger;

/// A page's chart range and its window at now.
#[derive(Debug, Clone, Copy)]
pub(super) struct Ranged {
    pub range: Range,
    window: Window,
    now: Timestamp,
}

impl Ranged {
    /// `range` on `db` (a reader) at fleetd's now; `all` starts at the
    /// fleet's first event.
    pub fn new(fleet: &Fleet, db: &FleetDb, range: Range) -> Result<Self, ErrorBody> {
        let first = match range {
            Range::All => charts::first_event(db.db()).map_err(sqlite)?,
            Range::Days(_) => None,
        };
        let now = fleet.clock().now();
        Ok(Self { range, window: range.window(now, first), now })
    }

    /// The x labels of the window's days: `12-04`.
    fn days(&self) -> Vec<String> {
        self.window.days().map(|d| mmdd(&d.to_string())).collect()
    }
}

/// The range of a page's query (`?days=<n|all>`): never fails.
pub(super) fn range_of(query: &[(String, String)]) -> Range {
    Range::parse(query.iter().find(|(k, _)| k == "days").map(|(_, v)| v.as_str()))
}

fn sqlite(e: rusqlite::Error) -> ErrorBody {
    error_body(&e.into())
}

/// `2026-12-04` as `12-04`.
fn mmdd(day: &str) -> String {
    day.get(5..).unwrap_or(day).to_owned()
}

/// The range line and the chart rows of a page at `path`.
fn page(path: &str, r: &Ranged, rows: &[Html]) -> String {
    let mut out = range_line(path, r.range).into_string();
    for row in rows {
        out.push_str(row.as_str());
    }
    out
}

/// The range line and the chart rows of `s`'s page `tab` over `range`,
/// `rows` drawing them from its replica `replica`; nothing for a
/// subsession with fewer than two model steps (`fleetd/dashboard.md`,
/// "Charts"). Under the page's notices and status line, above its tables.
pub(super) fn primitive(
    fleet: &Fleet,
    db: &FleetDb,
    s: &Subject,
    replica: &Connection,
    (tab, range): (Tab, Range),
    rows: impl FnOnce(&Ranged) -> Result<Vec<Html>, ErrorBody>,
) -> Result<String, ErrorBody> {
    if s.kind() == Kind::Subsession && charts::model_steps(replica).map_err(sqlite)? < 2 {
        return Ok(String::new());
    }
    let r = Ranged::new(fleet, db, range)?;
    Ok(page(&who::href(s, tab), &r, &rows(&r)?))
}

/// The Fleet page's charts: the range line and rows, and each agent's
/// `Steps / day` spark for its row of the agents table, by name.
pub(super) struct FleetCharts {
    pub rows: String,
    sparks: Vec<(String, Html)>,
}

impl FleetCharts {
    /// The spark of `agent`'s row: `-` with no step in the range.
    pub fn spark(&self, agent: &str) -> Html {
        self.sparks
            .iter()
            .find(|(a, _)| a == agent)
            .map_or_else(super::ui::absent, |(_, s)| s.clone())
    }
}

/// The Fleet page's charts for `f` (its agents in the table's order).
pub(super) fn fleet(
    fleet: &Fleet,
    db: &FleetDb,
    f: &FleetView,
    r: &Ranged,
) -> Result<FleetCharts, ErrorBody> {
    let steps = charts::agent_days(db.db(), r.window).map_err(sqlite)?;
    let usage = charts::model_days(db.db(), None, r.window).map_err(sqlite)?;
    let lanes = charts::fleet_timeline(db.db(), fleet.data(), r.window, r.now)
        .map_err(|e| error_body(&e))?;
    let days = r.days();
    let names: Vec<&str> = f.agents.iter().map(super::views::AgentRow::name).collect();
    let sparks = names
        .iter()
        .map(|a| {
            let values = steps.get(a).map(|s| s.values.clone()).unwrap_or_default();
            let points: Vec<(String, f64)> =
                days.iter().zip(values).map(|(d, v)| (d.clone(), num(v))).collect();
            ((*a).to_owned(), spark(Unit::Count, &points))
        })
        .collect();
    let heat = names.iter().fold(
        Heat::new(Frame::new("Model steps by agent and day"), Unit::Count, days.clone()),
        |h, a| h.row(a, values(&steps, a)),
    );
    let pick = |f: fn(&charts::DayUsage) -> u64| usage.iter().map(f).collect::<Vec<u64>>();
    let tokens = Columns::new(Frame::new("Tokens per day").span(3).detail(), Unit::Count)
        .x("Day", days.clone())
        .series(token("cache read", &pick(|d| d.cache_read)))
        .series(token("cache write", &pick(|d| d.cache_write)))
        .series(token("input", &pick(|d| d.input_tokens)))
        .series(token("output", &pick(|d| d.output_tokens)));
    let cost: Vec<f64> = usage.iter().map(|d| num(d.cost_micros) / 1e6).collect();
    let cost = Columns::new(Frame::new("Cost per day").span(3).detail(), Unit::Usd)
        .x("Day", days)
        .series(Series::new("cost", Ent::Measure, cost));
    let rows = page(
        "/",
        r,
        &[row(&[heat.render(), tokens.render(), cost.render()]), row(&[timeline(f, &lanes, r)])],
    );
    Ok(FleetCharts { rows, sparks })
}

fn token(name: &str, values: &[u64]) -> Series {
    Series::counts(name, Ent::Of(Family::Token), values)
}

/// The values of `name`'s series, a zero a day without one.
fn values(days: &DaySeries, name: &str) -> Vec<f64> {
    days.get(name).map_or_else(
        || vec![0.0; days.window.len()],
        |s| s.values.iter().map(|&v| num(v)).collect(),
    )
}

/// Whether fleetd sees the agent's agentd down now.
fn down_now(status: &Status) -> bool {
    matches!(status, Status::Vm(_) | Status::Failed | Status::CrashLoop | Status::Silent)
}

/// The timeline's kinds, numbered in this order.
const WORKING: usize = 0;
const PAUSED: usize = 1;
const DOWN: usize = 2;
const KILL: usize = 3;
const ALERT: usize = 4;
const START: usize = 5;

/// The Fleet page's timeline: a lane an agent in the table's order, then
/// fleetd's.
fn timeline(f: &FleetView, lanes: &charts::FleetTimeline, r: &Ranged) -> Html {
    let (lo, hi) = (r.window.since(), r.window.until().min(r.now.as_millis()));
    let span = |kind, s: &charts::Span, what: &str| {
        let (a, b) = (s.start.as_millis(), s.end.as_millis());
        Mark::span(kind, a, b, &format!("{what} {}-{}", clock(a), clock(b)))
    };
    let mut t = Timeline::new(Frame::new("Timeline").span(12), lo, hi)
        .kind("working", Shape::Bar, Ent::Measure)
        .kind("paused", Shape::Thin, Ent::Paused)
        .kind("agentd down", Shape::Thin, Ent::Neutral)
        .kind("kill switch", Shape::Thin, Ent::Failed)
        .kind("alert", Shape::Dot, Ent::Failed)
        .kind("fleetd start", Shape::Tick, Ent::Neutral);
    for a in &f.agents {
        let mut marks = Vec::new();
        if let Some((_, l)) = lanes.agents.iter().find(|(n, _)| n == a.name()) {
            marks.extend(l.working.iter().map(|s| span(WORKING, s, "working")));
            marks.extend(l.paused.iter().map(|s| span(PAUSED, s, "paused")));
            marks.extend(l.down.iter().map(|s| span(DOWN, s, "agentd down")));
            let alerts = l.marks.iter().filter(|m| m.kind == "alert_raised");
            let event = |m: &charts::Mark| super::heads::href(a.name(), Tab::Event(m.seq.0));
            marks.extend(alerts.map(|m| point(ALERT, m, &event(m))));
        }
        if down_now(&a.view.status) {
            let from = a.view.last_contact.as_millis().clamp(lo, hi);
            marks.push(Mark::span(DOWN, from, hi, &format!("agentd down since {}", clock(from))));
        }
        t = t.lane(a.name(), marks);
    }
    let fleetd = &lanes.fleetd;
    let mut marks: Vec<Mark> =
        fleetd.kill_switch.iter().map(|s| span(KILL, s, "kill switch")).collect();
    for m in &fleetd.marks {
        let kind = if m.kind == "alert" { ALERT } else { START };
        // A fleet event has no page of its own: the Events page from it.
        let seq = m.seq.0;
        marks.push(point(kind, m, &format!("/events?before={}#event-{seq}", seq + 1)));
    }
    t.lane("fleetd", marks).render()
}

/// An event mark: its kind and time, linked to `href`.
fn point(kind: usize, m: &charts::Mark, href: &str) -> Mark {
    let ts = m.ts.as_millis();
    Mark::at(kind, ts, &format!("{} {}", m.kind, clock(ts))).href(href)
}

/// `12-04 14:30` UTC.
fn clock(ms: i64) -> String {
    let day = charts::Day(ms.div_euclid(charts::DAY_MS)).to_string();
    let m = ms.rem_euclid(charts::DAY_MS) / 60_000;
    format!("{} {:02}:{:02}", mmdd(&day), m / 60, m % 60)
}

/// The Alerts page's charts: alerts by kind and time to ack.
pub(super) fn alerts(db: &FleetDb, r: &Ranged) -> Result<String, ErrorBody> {
    let kinds = charts::alerts_by_kind(db.db(), r.window).map_err(sqlite)?;
    let acks = charts::ack_times(db.db(), r.window).map_err(sqlite)?;
    let bars = kinds
        .iter()
        .fold(Bars::new(Frame::new("Alerts by kind").detail(), Unit::Count), |b, (code, n)| {
            b.bar(code, vec![num(*n)])
        });
    let ack = Columns::new(Frame::new("Time to ack").detail(), Unit::Count)
        .x("Time to ack", acks.iter().map(|b| b.label.to_owned()).collect())
        .cat()
        .series(Series::counts(
            "acked",
            Ent::Measure,
            &acks.iter().map(|b| b.count).collect::<Vec<_>>(),
        ));
    Ok(page("/alerts", r, &[row(&[bars.render(), ack.render()])]))
}

/// The Inbox page's charts: the items that wait now by age, and the items
/// received per day by source.
pub(super) fn inbox(fleet: &Fleet, db: &FleetDb, r: &Ranged) -> Result<String, ErrorBody> {
    let ages =
        charts::fleet_waiting_by_age(db.db(), fleet.data(), r.now).map_err(|e| error_body(&e))?;
    let received =
        charts::fleet_inbox_days(db.db(), fleet.data(), r.window).map_err(|e| error_body(&e))?;
    let pending: Vec<u64> = ages.iter().map(|b| b.pending).collect();
    let deferred: Vec<u64> = ages.iter().map(|b| b.deferred).collect();
    let waiting = Columns::new(Frame::new("Waiting now, by age").detail(), Unit::Count)
        .x("Age", ages.iter().map(|b| b.label.to_owned()).collect())
        .cat()
        .series(Series::counts("pending", Ent::Measure, &pending))
        .series(Series::counts("deferred", Ent::Neutral, &deferred));
    let per_day =
        stacked(Frame::new("Received per day").detail(), r, &received, Ent::Of(Family::Source));
    Ok(page("/inbox", r, &[row(&[waiting.render(), per_day])]))
}

/// The Events page's charts: fleet events per day by actor, and by kind.
pub(super) fn events(db: &FleetDb, r: &Ranged) -> Result<String, ErrorBody> {
    let days = charts::events_days(db.db(), r.window).map_err(sqlite)?;
    let kinds = charts::events_by_kind(db.db(), r.window).map_err(sqlite)?;
    let per_day =
        stacked(Frame::new("Events per day, by actor").detail(), r, &days, Ent::Of(Family::Actor));
    let bars = kinds
        .iter()
        .fold(Bars::new(Frame::new("Events by kind").detail(), Unit::Count), |b, (kind, n)| {
            b.bar(kind, vec![num(*n)])
        });
    Ok(page("/events", r, &[row(&[per_day, bars.render()])]))
}

/// Columns of a day series, a stacked series an entity of its family.
fn stacked(frame: Frame, r: &Ranged, days: &DaySeries, ent: Ent) -> Html {
    days.series
        .iter()
        .fold(Columns::new(frame, Unit::Count).x("Day", r.days()), |c, s| {
            c.series(Series::counts(&s.name, ent, &s.values))
        })
        .render()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_without_days_is_the_default_range_and_times_are_utc() {
        assert_eq!(range_of(&[]), Range::default());
        let q = [("before".to_owned(), "9".to_owned()), ("days".to_owned(), "all".to_owned())];
        assert_eq!(range_of(&q), Range::All);
        assert_eq!(clock(charts::DAY_MS * 20_000 + 14 * 3_600_000 + 30 * 60_000), "10-04 14:30");
        assert!(down_now(&Status::Silent) && !down_now(&Status::Paused));
    }
}
