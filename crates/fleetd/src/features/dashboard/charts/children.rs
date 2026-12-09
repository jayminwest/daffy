//! The Children page's chart (`fleetd/dashboard.md`, "Charts"): the
//! steps of the Children table's first rows, in its order (so no detail
//! table), a mark under a subsession that did not end `done`, which the
//! caption's note names. The range does not apply: the page has no range
//! line.

use daffy_core::fleet::dashboard::charts;
use daffy_core::fleet::supervision::children::Child;

use super::super::ui::Html;
use super::super::ui::chart::columns::Columns;
use super::super::ui::chart::{Ent, Frame, Series, Unit, row};
use super::super::who;

/// The page's chart row from the Children table's rows; nothing without a
/// child.
pub(in crate::features::dashboard) fn rows(children: &[Child]) -> Html {
    if children.is_empty() {
        return Html::default();
    }
    let cols = charts::steps_per_child(children);
    let steps: Vec<u64> = cols.iter().map(|c| c.steps).collect();
    let title = format!("Steps per child, last {}", charts::CHILDREN);
    let chart = Columns::new(Frame::new(&title).span(12), Unit::Count)
        .x("Child", cols.iter().map(|c| who::rel(&c.path)).collect())
        .series(Series::counts("steps", Ent::Measure, &steps))
        .failed(cols.iter().map(|c| c.marked).collect());
    // One series has no legend ("Text", rule 4): the note names the mark.
    let chart =
        if cols.iter().any(|c| c.marked) { chart.note("red: ended, not done") } else { chart };
    row(&[chart.render()])
}
