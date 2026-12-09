//! `/procedures`: each procedure as `daffy proc ls` gives it, with its
//! next scheduled fire and the cost of its runs' model calls in the last
//! 24 hours, then the newest runs of every procedure.

use std::time::Duration;

use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::procedures::{self as procs, Listed, RunFilter};
use daffy_core::{Timestamp, timefmt};

use super::{body, run};
use crate::Fleet;
use crate::features::dashboard::fleet_page::cost_cell;
use crate::features::dashboard::lists::when_html;
use crate::features::dashboard::ui::block;
use crate::features::dashboard::ui::inline::{self, Tone, link, tone};
use crate::features::dashboard::ui::notice::{Line, Look, para};
use crate::features::dashboard::ui::table::{Row, Table};
use crate::features::dashboard::ui::{Html, Kind};

/// How many runs the list shows.
const RUNS: usize = 20;

/// The window of the cost column.
const DAY: Duration = Duration::from_hours(24);

/// The page's `<main>`.
pub(super) fn main(fleet: &Fleet, db: &FleetDb) -> Result<String, ErrorBody> {
    let now = fleet.clock().now();
    let listed = procs::procedures(db.db(), now).map_err(|e| body(&e))?;
    let since = Timestamp(now.as_millis() - i64::try_from(DAY.as_millis()).unwrap_or(0));
    let count = Line::new().text("Procedures ").markup(&inline::tone_id(
        "proc-count",
        &format!("({})", listed.len()),
        Tone::Gray,
    ));
    let add = Line::new()
        .text("Add a procedure with ")
        .code("daffy proc add <name> <file>")
        .text("; open one to edit, run or disable it.");
    let rows = listed.iter().map(|p| row(p, procs::cost_since(db.db(), &p.name, since).ok(), now));
    let table = Table::new(Some("procedures"))
        .stack()
        .col("Name", Kind::Ident)
        .col("Ver", Kind::Num)
        .col("State", Kind::Status)
        .col("Triggers", Kind::Ident)
        .col("Next fire", Kind::Time)
        .col("Last run", Kind::Prose)
        .col("24 h cost", Kind::Num)
        .col("Description", Kind::Prose)
        .empty("No procedures.")
        .rows(rows);
    let mut main = format!(
        "{}{}{}{}",
        block::title(&count),
        para(None, Look::Hint, &add),
        table.render(),
        block::h2("Recent runs")
    );
    let filter = RunFilter { procedure: None, status: None, limit: RUNS };
    let runs = procs::runs(db.db(), &filter).map_err(|e| body(&e))?;
    main.push_str(&run::table(&runs, now, true));
    Ok(main)
}

/// One procedure's row.
fn row(p: &Listed, cost: Option<u64>, now: Timestamp) -> Row {
    let state = if p.enabled { Html::text("enabled") } else { tone("disabled", Tone::Amber) };
    let triggers = if p.triggers.is_empty() { "manual".to_owned() } else { p.triggers.join(", ") };
    let next = p.next_fire.map(|t| {
        when_html(t, now).then(&tone(&format!(" ({})", timefmt::relative(t, now)), Tone::Gray))
    });
    let last = p.last_run.as_ref().map(|r| {
        let at = when_html(r.ended_at.or(r.started_at).unwrap_or(r.queued_at), now);
        link(&format!("/runs/{}", r.run), &format!("#{}", r.run))
            .then(&Html::text(" "))
            .then(&super::status_cell(&r.status))
            .then(&Html::text(" "))
            .then(&at)
    });
    let name = Line::new().bold_link(&format!("/procedures/{}", p.name), &p.name);
    Row::new()
        .id(format!("proc-{}", p.name))
        .cell(Html::from(name))
        .cell(format!("v{}", p.version.version))
        .cell(state)
        .cell(triggers)
        .cell(next)
        .cell(last)
        .cell(cost.map(|c| cost_cell(c, None)))
        .cell(p.description.as_str())
}
