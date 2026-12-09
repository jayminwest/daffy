//! The Model page's charts (`fleetd/dashboard.md`, "Charts"): the last
//! 50 calls (the Calls table's rows, so no detail table) as two plots on
//! one x, tokens stacked by kind above cost, a mark under each failed
//! call; seconds against output tokens of each finished call in the range;
//! and steps by model, ok and failed, only with two models or more (Text
//! rule 6).

use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::dashboard::Call;
use daffy_core::fleet::dashboard::charts;

use super::super::ui::Html;
use super::super::ui::chart::bars::Bars;
use super::super::ui::chart::columns::Columns;
use super::super::ui::chart::xy::Scatter;
use super::super::ui::chart::{Ent, Family, Frame, Series, Unit, num, row};
use super::{Ranged, sqlite};

/// The page's chart rows for the path `path`, `calls` its Calls table
/// (newest first).
pub(in crate::features::dashboard) fn rows(
    db: &FleetDb,
    path: &str,
    calls: &[Call],
    r: &Ranged,
) -> Result<Vec<Html>, ErrorBody> {
    let latency = charts::latency(db.db(), path, r.window).map_err(sqlite)?;
    let models = charts::steps_by_model(db.db(), path, r.window).map_err(sqlite)?;
    let scatter = latency
        .iter()
        .fold(
            Scatter::new(
                Frame::new("Seconds against output tokens, per step").detail(),
                ("Output tokens", Unit::Count),
                ("Seconds", Unit::Secs),
            ),
            |s, l| {
                let secs = num(l.duration_ms) / 1000.0;
                s.point(&format!("step {}", l.step_id), num(l.output_tokens), secs)
            },
        )
        .render();
    let by_model = if models.len() < 2 {
        Html::default()
    } else {
        models
            .iter()
            .fold(
                Bars::new(Frame::new("Steps by model").detail(), Unit::Count)
                    .parts(&[("ok", Ent::Measure), ("failed", Ent::Failed)]),
                |b, m| b.bar(&m.name, vec![num(m.ok), num(m.failed)]),
            )
            .render()
    };
    let (tokens, cost) = last_calls(calls);
    Ok(vec![row(&[tokens, cost]), row(&[scatter, by_model])])
}

/// "Last 50 calls": tokens by kind, and cost, oldest call first.
fn last_calls(calls: &[Call]) -> (Html, Html) {
    let calls: Vec<&Call> = calls.iter().rev().collect();
    let x: Vec<String> = calls.iter().map(|c| format!("step {}", c.step_id)).collect();
    let failed: Vec<bool> = calls.iter().map(|c| c.failed()).collect();
    let token = |name: &str, f: fn(&Call) -> u64| {
        let values: Vec<u64> = calls.iter().map(|c| f(c)).collect();
        Series::counts(name, Ent::Of(Family::Token), &values)
    };
    let tokens = Columns::new(Frame::new("Last 50 calls: tokens").span(12), Unit::Count)
        .x("Call", x.clone())
        .series(token("cache read", |c| c.cache_read))
        .series(token("cache write", |c| c.cache_write))
        .series(token("input", |c| c.input_tokens))
        .series(token("output", |c| c.output_tokens))
        .failed(failed.clone())
        .render();
    let cost = calls.iter().map(|c| num(c.cost_micros) / 1e6).collect();
    let cost = Columns::new(Frame::new("Last 50 calls: cost").span(12), Unit::Usd)
        .x("Call", x)
        .series(Series::new("cost", Ent::Measure, cost))
        .failed(failed)
        .render();
    (tokens, cost)
}
