//! The Overview's small charts (`fleetd/dashboard.md`, "Charts"; L12):
//! one `figure.chart.mini` a primitive cell, above its table, each from
//! the read the primitive's page charts draw (invariant 14).
//!
//! - Context: request bytes per model step, a line with a rule at each
//!   compaction.
//! - Model: cost per call of the last 50, columns with a mark under a
//!   failed call; the range does not apply.
//! - Trigger: inbox items received per day.
//! - Tools: tool steps by tool, the top 4, ok and failed.
//! - Harness: a timeline of three lanes, working, paused and alert.

use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::dashboard::charts;
use daffy_core::fleet::dashboard::{Call, Subject};
use rusqlite::Connection;

use super::super::ui::Html;
use super::super::ui::chart::bars::Bars;
use super::super::ui::chart::columns::Columns;
use super::super::ui::chart::timeline::{Mark, Shape, Timeline};
use super::super::ui::chart::{Ent, Frame, Series, Unit, num};
use super::super::who;
use super::context::request_line;
use super::harness::{event, spans};
use super::{Ranged, clock, sqlite};

/// The tools "Tool steps" shows on the Overview.
const TOP_TOOLS: usize = 4;

/// The five small charts of one subject, one a cell.
pub(in crate::features::dashboard) struct Minis {
    pub context: Html,
    pub model: Html,
    pub trigger: Html,
    pub tools: Html,
    pub harness: Html,
}

/// The small charts of `s`, from its replica `replica` and `db` (a
/// reader) over `r`.
pub(in crate::features::dashboard) fn minis(
    db: &FleetDb,
    replica: &Connection,
    s: &Subject,
    r: &Ranged,
) -> Result<Minis, ErrorBody> {
    Ok(Minis {
        context: context(&charts::request_bytes(replica, r.window).map_err(sqlite)?),
        model: model(&charts::last_calls(db.db(), &s.path().to_string()).map_err(sqlite)?),
        trigger: trigger(&charts::inbox_days(replica, r.window).map_err(sqlite)?, r),
        tools: tools(&charts::tool_steps(replica, r.window).map_err(sqlite)?),
        harness: harness(&charts::lanes(replica, r.window, r.now).map_err(sqlite)?, s, r),
    })
}

fn context(b: &charts::RequestBytes) -> Html {
    request_line(Frame::new("Request bytes per step").mini(), b)
}

fn model(calls: &[Call]) -> Html {
    let x = calls.iter().map(|c| format!("step {}", c.step_id)).collect();
    let cost = calls.iter().map(|c| num(c.cost_micros) / 1e6).collect();
    Columns::new(Frame::new("Cost per call, last 50").mini(), Unit::Usd)
        .x("Call", x)
        .series(Series::new("cost", Ent::Measure, cost))
        .failed(calls.iter().map(Call::failed).collect())
        .render()
}

fn trigger(days: &charts::DaySeries, r: &Ranged) -> Html {
    Columns::new(Frame::new("Inbox items per day").mini(), Unit::Count)
        .x("Day", r.days())
        .series(Series::counts("items", Ent::Measure, &days.totals()))
        .render()
}

fn tools(steps: &[charts::Ranked]) -> Html {
    steps
        .iter()
        .take(TOP_TOOLS)
        .fold(
            Bars::new(Frame::new("Tool steps, top 4").mini(), Unit::Count)
                .parts(&[("ok", Ent::Measure), ("failed", Ent::Failed)]),
            |b, t| b.bar(&t.name, vec![num(t.ok), num(t.failed)]),
        )
        .render()
}

fn harness(l: &charts::Lanes, s: &Subject, r: &Ranged) -> Html {
    let (lo, hi) = (r.window.since(), r.window.until().min(r.now.as_millis()));
    let base = who::base(s);
    let alerts = l.marks.iter().filter(|m| m.kind == "alert_raised").map(|m| {
        let ts = m.ts.as_millis();
        Mark::at(2, ts, &format!("alert {}", clock(ts))).href(&event(&base, m))
    });
    Timeline::new(Frame::new("Working, paused, alert").mini(), lo, hi)
        .kind("working", Shape::Bar, Ent::Measure)
        .kind("paused", Shape::Thin, Ent::Paused)
        .kind("alert", Shape::Dot, Ent::Failed)
        .lane("working", spans(0, &l.working, "working"))
        .lane("paused", spans(1, &l.paused, "paused"))
        .lane("alert", alerts.collect())
        .render()
}
