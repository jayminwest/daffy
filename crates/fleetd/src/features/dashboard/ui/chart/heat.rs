//! The heatmap (`fleetd/dashboard-design.md`, "Charts"): a count over two
//! axes (agent by day, weekday by hour) as a `table`, a row a name; a
//! cell's class is one of six steps (`h0` to `h5`) of one hue over the
//! surface. The scale is square-root when the largest value is over 20
//! times the median, and the note says so. At most seven column labels,
//! four on a phone, each centered over its column as a columns chart's
//! under its slot. Under the table the scale ramp: 0, the six steps, the
//! largest value.

use std::fmt::Write as _;

use super::axis::{head_cells, widest};
use super::{Frame, Unit, name_title};
use crate::features::dashboard::ui::{Html, Kind};
use crate::html::escape;

/// The note of the square-root scale.
pub(super) const SQRT_NOTE: &str = "square-root scale";

/// A heatmap: `Heat::new(Frame::new("Model steps by agent and day"),
/// Unit::Count, days).row("pm", steps).render()`.
pub(in crate::features::dashboard) struct Heat {
    frame: Frame,
    unit: Unit,
    cols: Vec<String>,
    rows: Vec<(String, Vec<f64>)>,
}

impl Heat {
    /// A heatmap whose columns are labeled `cols` (`12-04`, `14`).
    pub fn new(frame: Frame, unit: Unit, cols: Vec<String>) -> Self {
        Self { frame, unit, cols, rows: Vec::new() }
    }

    /// A row: its name and a value a column.
    pub fn row(mut self, name: &str, values: Vec<f64>) -> Self {
        self.rows.push((name.to_owned(), values));
        self
    }

    pub fn render(self) -> Html {
        let mut nonzero: Vec<f64> =
            self.rows.iter().flat_map(|(_, v)| v.iter().copied()).filter(|v| *v > 0.0).collect();
        if nonzero.is_empty() || self.cols.is_empty() {
            return self.frame.none();
        }
        nonzero.sort_by(f64::total_cmp);
        let max = nonzero.last().copied().unwrap_or(1.0);
        let median = nonzero[nonzero.len() / 2];
        let sqrt = max > 20.0 * median;
        let mut out = String::from("<div class=\"plot\"><table class=\"heat\">");
        out.push_str(&self.head());
        out.push_str("<tbody>");
        for (name, values) in &self.rows {
            let _ = write!(
                out,
                "<tr><th class=\"id\"{}>{}</th>",
                name_title(name),
                Kind::Ident.render(name)
            );
            for (i, col) in self.cols.iter().enumerate() {
                let v = values.get(i).copied().unwrap_or(0.0);
                let _ = write!(
                    out,
                    "<td class=\"{}\" title=\"{}\"></td>",
                    step(v, max, sqrt),
                    escape(&format!("{name}, {col}: {}", self.unit.exact(v)))
                );
            }
            out.push_str(REST);
            out.push_str("</tr>");
        }
        out.push_str("</tbody></table>");
        out.push_str(&ramp(self.unit, max));
        out.push_str("</div>");
        self.frame.render("", sqrt.then_some(SQRT_NOTE), "", &out, None)
    }

    /// The column labels: at most seven, each centered over its column
    /// in a cell of the columns around it, every other one hidden on a
    /// phone (keeping its place); the columns between in empty cells.
    fn head(&self) -> String {
        let mut out = String::from("<thead><tr><th></th>");
        for (span, label) in head_cells(self.cols.len(), widest(&self.cols)) {
            let span = if span == 1 { String::new() } else { format!(" colspan=\"{span}\"") };
            match label {
                Some((col, hide)) => {
                    let wide = if hide { " wide" } else { "" };
                    let _ = write!(
                        out,
                        "<th class=\"time{wide}\"{span}>{}</th>",
                        escape(self.cols.get(col).map_or("", String::as_str))
                    );
                }
                None => {
                    let _ = write!(out, "<th{span}></th>");
                }
            }
        }
        out.push_str(REST);
        out.push_str("</tr></thead>");
        out
    }
}

/// The scale ramp: `0`, a swatch a step (`h0` to `h5`), the largest value.
fn ramp(unit: Unit, max: f64) -> String {
    let mut out = String::from("<div class=\"ramp\"><span class=\"num\">0</span>");
    for s in STEPS {
        let _ = write!(out, "<i class=\"{s}\"></i>");
    }
    let _ = write!(out, "<span class=\"num\">{}</span></div>", escape(&unit.exact(max)));
    out
}

/// The empty last cell of a row: the table's width less whole 64ths of a
/// pixel a column is left to the last column, and this one takes it, so
/// the columns of the days are equal to the pixel (`daffy.css`).
const REST: &str = "<th></th>";

/// The six steps, none first.
const STEPS: [&str; 6] = ["h0", "h1", "h2", "h3", "h4", "h5"];

/// The class of `v`'s step: `h0` for none, else `h1` to `h5` by its
/// share of `max` (of their square roots on the square-root scale).
fn step(v: f64, max: f64, sqrt: bool) -> &'static str {
    if v <= 0.0 {
        return STEPS[0];
    }
    let r = if sqrt { (v / max).sqrt() } else { v / max };
    STEPS[1 + [0.2, 0.4, 0.6, 0.8].iter().filter(|t| r > **t).count()]
}
