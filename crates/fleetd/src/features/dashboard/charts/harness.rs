//! The Harness page's chart (`fleetd/dashboard.md`, "Charts"): the
//! replica's timeline, a lane a kind: working, paused, agentd (down and
//! its starts), definition loads, compactions, alerts and child starts. A
//! lane with nothing in the range is left out.

use daffy_core::control::ErrorBody;
use daffy_core::fleet::dashboard::charts::{self, Span};
use rusqlite::Connection;

use super::super::ui::Html;
use super::super::ui::chart::timeline::{Mark, Shape, Timeline};
use super::super::ui::chart::{Ent, Frame, row};
use super::{Ranged, clock, sqlite};

/// The kinds of mark, numbered in this order.
const KINDS: [(&str, Shape, Ent); 8] = [
    ("working", Shape::Bar, Ent::Measure),
    ("paused", Shape::Thin, Ent::Paused),
    ("agentd down", Shape::Thin, Ent::Neutral),
    ("agentd start", Shape::Tick, Ent::Neutral),
    ("definition load", Shape::Square, Ent::Measure),
    ("compaction", Shape::Ring, Ent::Measure),
    ("alert", Shape::Dot, Ent::Failed),
    ("child start", Shape::Tick, Ent::Measure),
];

/// The page's chart row, from the replica `replica` of the subject whose
/// pages are under `base` (`who::base`), each event mark linked to its
/// page.
pub(in crate::features::dashboard) fn rows(
    replica: &Connection,
    base: &str,
    r: &Ranged,
) -> Result<Vec<Html>, ErrorBody> {
    let l = charts::lanes(replica, r.window, r.now).map_err(sqlite)?;
    let (lo, hi) = (r.window.since(), r.window.until().min(r.now.as_millis()));
    let marks = |kind: usize, events: &[&str]| -> Vec<Mark> {
        l.marks
            .iter()
            .filter(|m| events.contains(&m.kind.as_str()))
            .map(|m| {
                let ts = m.ts.as_millis();
                Mark::at(kind, ts, &format!("{} {}", KINDS[kind].0, clock(ts)))
                    .href(&event(base, m))
            })
            .collect()
    };
    let mut agentd = spans(2, &l.down, "agentd down");
    agentd.extend(marks(3, &["agentd_started"]));
    let lanes = [
        ("working", spans(0, &l.working, "working")),
        ("paused", spans(1, &l.paused, "paused")),
        ("agentd", agentd),
        ("definition", marks(4, &["definition_loaded"])),
        ("compaction", marks(5, &["compaction_completed"])),
        ("alert", marks(6, &["alert_raised"])),
        ("children", marks(7, &["subsession_started", "subagent_started"])),
    ];
    let t = KINDS
        .iter()
        .fold(Timeline::new(Frame::new("Timeline").span(12), lo, hi), |t, (name, shape, ent)| {
            t.kind(name, *shape, *ent)
        });
    let t = lanes
        .into_iter()
        .filter(|(_, m)| !m.is_empty())
        .fold(t, |t, (name, marks)| t.lane(name, marks));
    Ok(vec![row(&[t.render()])])
}

/// The page of the event `m` of the subject under `base`.
pub(super) fn event(base: &str, m: &charts::Mark) -> String {
    format!("{base}/events/{}", m.seq.0)
}

/// The marks of kind `kind` for `spans`, each titled `what` and its
/// times.
pub(super) fn spans(kind: usize, spans: &[Span], what: &str) -> Vec<Mark> {
    spans
        .iter()
        .map(|s| {
            let (a, b) = (s.start.as_millis(), s.end.as_millis());
            Mark::span(kind, a, b, &format!("{what} {}-{}", clock(a), clock(b)))
        })
        .collect()
}
