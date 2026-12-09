//! The spark (`fleetd/dashboard-design.md`, "Charts"): a series in a
//! table cell, no axis and no label; the last column `--blu`, the others
//! `--rule`, on a baseline; a column that is not zero is at least 2 px
//! high. Hidden on a phone (`wide`).

use std::fmt::Write as _;

use super::{Unit, at, fl, nice_top, title};
use crate::features::dashboard::ui::{Html, absent};

/// The least height of a column that is not zero, in percent: 2 px of
/// the spark's 16 px (`daffy.css`).
const MIN_H: f64 = 12.5;

/// A spark of `points` (each its name, `12-04`, and value); all zero or
/// none is `-` in gray.
pub(in crate::features::dashboard) fn spark(unit: Unit, points: &[(String, f64)]) -> Html {
    let max = points.iter().map(|p| p.1).fold(0.0, f64::max);
    if max <= 0.0 {
        return absent();
    }
    let (n, top) = (points.len(), nice_top(unit, max));
    let mut out = String::from(
        "<svg class=\"spark wide\"><line x1=\"0\" x2=\"100%\" y1=\"100%\" y2=\"100%\"/>",
    );
    for (i, (name, v)) in points.iter().enumerate() {
        let h = (v.max(0.0) / top * 100.0).max(if *v > 0.0 { MIN_H } else { 0.0 });
        let class = if i + 1 == n { " class=\"blu\"" } else { "" };
        let _ = write!(
            out,
            "<rect{class} x=\"{}%\" width=\"{}%\" y=\"{}%\" height=\"{}%\">{}</rect>",
            at((fl(i) + 0.1) / fl(n) * 100.0),
            at(80.0 / fl(n)),
            at(100.0 - h),
            at(h),
            title(&format!("{name}: {}", unit.exact(*v)))
        );
    }
    out.push_str("</svg>");
    Html::trusted(out)
}
