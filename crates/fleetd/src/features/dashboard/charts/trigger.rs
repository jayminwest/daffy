//! The Trigger page's charts (`fleetd/dashboard.md`, "Charts"): inbox
//! items received per day by source; the wake decisions of all time (wake,
//! defer, drop) with the delay of the delivered items from receipt to
//! delivery; and the arrivals of the range by UTC weekday and hour.

use daffy_core::control::ErrorBody;
use daffy_core::fleet::dashboard::charts;
use rusqlite::Connection;

use super::super::ui::Html;
use super::super::ui::chart::columns::Columns;
use super::super::ui::chart::heat::Heat;
use super::super::ui::chart::parts::Segments;
use super::super::ui::chart::{Ent, Family, Frame, Series, Unit, num, row};
use super::{Ranged, sqlite, stacked};

/// The arrivals heatmap's rows, Monday first.
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// The page's chart rows, from the replica `replica`.
pub(in crate::features::dashboard) fn rows(
    replica: &Connection,
    r: &Ranged,
) -> Result<Vec<Html>, ErrorBody> {
    let days = charts::inbox_days(replica, r.window).map_err(sqlite)?;
    let wake = charts::wake_decisions(replica).map_err(sqlite)?;
    let arrivals = charts::arrivals(replica, r.window).map_err(sqlite)?;
    let per_day =
        stacked(Frame::new("Inbox items per day").detail(), r, &days, Ent::Of(Family::Source));
    let decisions =
        Segments::new(Frame::new("Wake decisions, all time").span(12).detail(), Unit::Count)
            .part("wake", Ent::Measure, num(wake.wake))
            .part("defer", Ent::Neutral, num(wake.defer))
            .part("drop", Ent::Failed, num(wake.drop))
            .render();
    let delays: Vec<u64> = wake.delays.iter().map(|b| b.count).collect();
    let delay = Columns::new(Frame::new("Delay to delivery, all time").detail(), Unit::Count)
        .x("Delay", wake.delays.iter().map(|b| b.label.to_owned()).collect())
        .cat()
        .series(Series::counts("delivered", Ent::Measure, &delays))
        .render();
    let hours = (0..24).map(|h| format!("{h:02}")).collect();
    let heat = WEEKDAYS.iter().zip(arrivals).fold(
        Heat::new(Frame::new("Arrivals by weekday and hour, UTC").span(12), Unit::Count, hours),
        |h, (day, counts)| h.row(day, counts.iter().map(|&n| num(n)).collect()),
    );
    // The segmented bar is short: a row of its own, not beside a plot.
    Ok(vec![row(&[per_day, delay]), row(&[decisions]), row(&[heat.render()])])
}
