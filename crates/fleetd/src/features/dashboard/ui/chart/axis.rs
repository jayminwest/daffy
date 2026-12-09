//! The axes of a plot (`fleetd/dashboard-design.md`, "Charts"): the
//! round top of a y axis by its unit, its labels, the grid, and the x
//! labels of equal slots, each centered under its slot, so a columns
//! chart, a heatmap and a timeline of the same days line up.

use std::fmt::Write as _;

use super::{MAX_X, Unit};
use crate::html::escape;

/// The round top of a y axis whose largest value is `max`. A count's is
/// even, so its half is whole: below 10 the least even number at or above
/// `max` (1 for 1), from 10 the least of 1, 2, 4 or 5 times a power of
/// ten. Bytes: a power of two (`256 KB`, `512 KB`). Others: 1, 2 or 5
/// times a power of ten.
pub(super) fn nice_top(unit: Unit, max: f64) -> f64 {
    if max.is_nan() || max <= 0.0 || max.is_infinite() {
        return 1.0;
    }
    match unit {
        Unit::Count => count_top(max),
        Unit::Bytes => 2f64.powf(max.log2().ceil()).max(2.0),
        Unit::Usd | Unit::Secs => decimal_top(max, &[1.0, 2.0, 5.0, 10.0]),
    }
}

fn count_top(max: f64) -> f64 {
    let max = max.ceil();
    match max {
        m if m <= 1.0 => 1.0,
        m if m < 10.0 => m + m % 2.0,
        m => decimal_top(m, &[1.0, 2.0, 4.0, 5.0, 10.0]),
    }
}

/// The least of `steps` times a power of ten that is at least `max`.
fn decimal_top(max: f64, steps: &[f64]) -> f64 {
    let exp = 10f64.powf(max.log10().floor());
    steps.iter().map(|m| m * exp).find(|t| *t >= max).unwrap_or(10.0 * exp)
}

/// The labels of an axis from 0 to `top`, top first: the top, the half
/// and 0; a count whose top is 1 has no half (no label is fractional).
pub(super) fn labels(unit: Unit, top: f64) -> Vec<String> {
    let half = !(unit == Unit::Count && top <= 1.0);
    let mut out = vec![unit.short(top)];
    if half {
        out.push(unit.short(top / 2.0));
    }
    out.push("0".to_owned());
    out
}

/// The y axis of a plot from 0 to `top`.
pub(super) fn yax(unit: Unit, top: f64) -> String {
    let mut out = String::from("<div class=\"yax\">");
    for l in labels(unit, top) {
        let _ = write!(out, "<span class=\"num\">{}</span>", escape(&l));
    }
    out.push_str("</div>");
    out
}

/// The grid lines of a plot: its top, its half and its base.
pub(super) const GRID: &str = "<line x1=\"0\" x2=\"100%\" y1=\"0\" y2=\"0\"/>\
    <line x1=\"0\" x2=\"100%\" y1=\"50%\" y2=\"50%\"/>\
    <line x1=\"0\" x2=\"100%\" y1=\"100%\" y2=\"100%\"/>";

/// The characters of labels that the narrowest plot showing every label
/// (half a row at 700 px) holds, and the room between two labels: so
/// `step 11612` gets at most 4 labels where `12-04` gets 7.
const LINE_CH: usize = 50;
const GAP_CH: usize = 2;

/// The most labels an axis of labels `chars` characters long shows:
/// [`MAX_X`], fewer when they are long (at least one).
fn most(chars: usize) -> usize {
    (LINE_CH / (chars + GAP_CH)).clamp(1, MAX_X)
}

/// The characters of the longest of `labels`.
pub(super) fn widest(labels: &[String]) -> usize {
    labels.iter().map(|l| l.chars().count()).max().unwrap_or(0)
}

/// The labeled slots of `n` equal slots whose labels are at most `chars`
/// characters, each with whether a phone hides it (every other one past
/// four, so at most four show). Up to [`most`] slots (seven for short
/// labels), each; past that the slots fall in groups of the least odd
/// number from `n` / 7 that leaves at most [`most`] groups, the groups
/// centered on the axis, and each group's middle slot is labeled. So a label is as far from the axis's
/// ends as from its neighbors: one that does not reach a neighbor does not
/// reach past an end either.
pub(super) fn ticks(n: usize, chars: usize) -> Vec<(usize, bool)> {
    let most = most(chars);
    if n <= most {
        return (0..n).map(|i| (i, n > 4 && i % 2 == 1)).collect();
    }
    let mut group = n.div_ceil(MAX_X) | 1;
    while n / group > most {
        group += 2;
    }
    let k = n / group;
    let first = (n - k * group) / 2 + group / 2;
    (0..k).map(|j| (first + j * group, k > 4 && j % 2 == 1)).collect()
}

/// The x axis under `n` equal slots (`labels`, one a slot): a cell a
/// slot, the labeled ones holding their label centered on the slot
/// (`daffy.css` lays the cells out as equal columns). `all`: every slot
/// labeled at every width (the buckets of a `cat` plot).
pub(super) fn xax(labels: &[String], all: bool) -> String {
    if labels.is_empty() {
        return String::new();
    }
    let n = labels.len();
    let shown: Vec<(usize, bool)> =
        if all { (0..n).map(|i| (i, false)).collect() } else { ticks(n, widest(labels)) };
    let mut out = String::from("<div class=\"xax\">");
    let mut next = shown.iter().peekable();
    for (i, label) in labels.iter().enumerate() {
        match next.next_if(|(at, _)| *at == i) {
            Some((_, hide)) => {
                let wide = if *hide { " wide" } else { "" };
                let _ = write!(out, "<span class=\"time{wide}\">{}</span>", escape(label));
            }
            None => out.push_str("<span></span>"),
        }
    }
    out.push_str("</div>");
    out
}

/// The column labels of a heatmap's `n` columns, labels at most `chars`
/// characters, as header cells: each
/// labeled column centered in a cell of an odd number of columns, as
/// wide as the labels' spacing allows, the columns between in empty cells.
/// Each item: the columns a cell spans and its label (`None` for a gap)
/// with whether a phone hides it.
pub(super) fn head_cells(n: usize, chars: usize) -> Vec<(usize, Option<(usize, bool)>)> {
    let ticks = ticks(n, chars);
    let reach = ticks.windows(2).map(|w| (w[1].0 - w[0].0 - 1) / 2).min().unwrap_or(n);
    let mut out = Vec::new();
    let mut at = 0;
    for &(c, hide) in &ticks {
        let r = reach.min(c).min(n - 1 - c);
        if c - r > at {
            out.push((c - r - at, None));
        }
        out.push((2 * r + 1, Some((c, hide))));
        at = c + r + 1;
    }
    if n > at {
        out.push((n - at, None));
    }
    out
}
