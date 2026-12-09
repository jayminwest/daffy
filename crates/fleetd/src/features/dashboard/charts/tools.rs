//! The Tools page's charts (`fleetd/dashboard.md`, "Charts"): the tool
//! steps of the range by tool (the replica's `steps`), and the gateway
//! calls of the page's path by tool (`gateway_calls`), each ok and failed.

use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::dashboard::charts::{self, Ranked};
use rusqlite::Connection;

use super::super::ui::Html;
use super::super::ui::chart::bars::Bars;
use super::super::ui::chart::{Ent, Frame, Unit, num, row};
use super::{Ranged, sqlite};

/// The page's chart row for the path `path`, from its replica `replica`.
pub(in crate::features::dashboard) fn rows(
    db: &FleetDb,
    replica: &Connection,
    path: &str,
    r: &Ranged,
) -> Result<Vec<Html>, ErrorBody> {
    let steps = charts::tool_steps(replica, r.window).map_err(sqlite)?;
    let calls = charts::gateway_calls(db.db(), path, r.window).map_err(sqlite)?;
    Ok(vec![row(&[bars("Tool steps", &steps), bars("Gateway calls", &calls)])])
}

/// Ranked bars of `rows`, ok and failed, with their detail table.
fn bars(title: &str, rows: &[Ranked]) -> Html {
    rows.iter()
        .fold(
            Bars::new(Frame::new(title).detail(), Unit::Count)
                .parts(&[("ok", Ent::Measure), ("failed", Ent::Failed)]),
            |b, t| b.bar(&t.name, vec![num(t.ok), num(t.failed)]),
        )
        .render()
}
