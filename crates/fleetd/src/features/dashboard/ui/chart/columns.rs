//! Columns (`fleetd/dashboard-design.md`, "Charts"): a value per slot (a
//! day, a call, a bucket), stacked for the parts of a whole. Three y
//! labels (0, the half, a round top), at most seven x labels (four on a
//! phone), each centered under its slot; a plot of buckets (`cat`) labels
//! every slot at every width. A column is at most 24 px wide (its slot's
//! 80% when that is less); one that is not zero is at least 1 px high, a
//! floor that raises the whole column, its parts keeping their shares. A
//! red mark under a column is a failure.

use std::fmt::Write as _;

use super::{
    Ent, Frame, GRID, Hue, Series, Unit, at, fl, legend, nice_top, palette, title, xax, yax,
};
use crate::features::dashboard::ui::table::{Row, Table};
use crate::features::dashboard::ui::{Html, Kind};

/// The most series whose detail table has a column each; past that it
/// is narrow: the slot, its total and its parts in one cell.
const WIDE_SERIES: usize = 4;

/// The least height of a column that is not zero, in percent of the plot:
/// 1 px of the smallest plot (64 px).
const MIN_H: f64 = 1.6;

/// A columns chart: `Columns::new(Frame::new("Tokens per day"), Unit::Count)
/// .x("Day", days).series(Series::counts("input", Ent::Of(Family::Token),
/// &input)).render()`.
pub(in crate::features::dashboard) struct Columns {
    frame: Frame,
    unit: Unit,
    x_head: String,
    x: Vec<String>,
    series: Vec<Series>,
    failed: Vec<bool>,
    note: Option<String>,
    cat: bool,
}

impl Columns {
    pub fn new(frame: Frame, unit: Unit) -> Self {
        Self {
            frame,
            unit,
            x_head: String::new(),
            x: Vec::new(),
            series: Vec::new(),
            failed: Vec::new(),
            note: None,
            cat: false,
        }
    }

    /// The slots: their labels (`12-04`, `< 1 min`) and the head of their
    /// column in the detail table.
    pub fn x(mut self, head: &str, labels: Vec<String>) -> Self {
        head.clone_into(&mut self.x_head);
        self.x = labels;
        self
    }

    /// The slots are buckets (`< 1m`, `1d+`), at most eight: every label
    /// shown at every width (`vbars cat`).
    pub fn cat(mut self) -> Self {
        self.cat = true;
        self
    }

    /// A series, stacked on the ones before it.
    pub fn series(mut self, s: Series) -> Self {
        self.series.push(s);
        self
    }

    /// Which slots failed: a red mark under each.
    pub fn failed(mut self, failed: Vec<bool>) -> Self {
        self.failed = failed;
        self
    }

    /// The caption's note ("Text", rule 5): what the marks cannot say,
    /// at most four words (`red: not ended done`).
    pub fn note(mut self, note: &str) -> Self {
        self.note = Some(note.to_owned());
        self
    }

    pub fn render(mut self) -> Html {
        let n = self.x.len();
        let series = palette(std::mem::take(&mut self.series));
        let totals: Vec<f64> = (0..n).map(|i| series.iter().map(|(s, _)| s.at(i)).sum()).collect();
        if !totals.iter().any(|t| *t > 0.0) {
            return self.frame.none();
        }
        let top = nice_top(self.unit, totals.iter().copied().fold(0.0, f64::max));
        let one = series.len() == 1;
        let mut svg = format!("<svg>{GRID}");
        for (i, total) in totals.iter().enumerate().filter(|(_, t)| **t > 0.0) {
            let _ = write!(
                svg,
                "<svg x=\"{}%\" width=\"{}%\" height=\"100%\">",
                at((fl(i) + 0.1) / fl(n) * 100.0),
                at(80.0 / fl(n))
            );
            // Under the floor the whole column is raised to it, each part
            // by its share.
            let scale = (MIN_H / (total / top * 100.0)).max(1.0);
            let mut base = 100.0;
            for (s, hue) in series.iter().filter(|(s, _)| s.at(i) > 0.0) {
                let v = s.at(i);
                let h = v / top * 100.0 * scale;
                base -= h;
                let label = if one {
                    format!("{}: {}", self.x[i], self.unit.exact(v))
                } else {
                    format!("{}: {} {}", self.x[i], s.name, self.unit.exact(v))
                };
                let _ = write!(
                    svg,
                    "<rect class=\"{}\" x=\"50%\" width=\"24\" transform=\"translate(-12 0)\" \
                     y=\"{}%\" height=\"{}%\">{}</rect>",
                    hue.class(),
                    at(base.max(0.0)),
                    at(h),
                    title(&label)
                );
            }
            svg.push_str("</svg>");
        }
        svg.push_str("</svg>");
        let cat = if self.cat { " cat" } else { "" };
        let plot = format!(
            "<div class=\"plot vbars{cat}\">{}{svg}{}{}</div>",
            yax(self.unit, top),
            self.failures(),
            xax(&self.x, self.cat)
        );
        let names: Vec<(&str, Hue)> = series.iter().map(|(s, h)| (s.name.as_str(), *h)).collect();
        let table = self.table(&series);
        self.frame.render("", self.note.as_deref(), &legend(&names), &plot, Some((table, n)))
    }

    /// The strip of red marks under the failed slots; none if none failed.
    fn failures(&self) -> String {
        let n = self.x.len();
        if !self.failed.iter().take(n).any(|f| *f) {
            return String::new();
        }
        let mut out = String::from("<svg>");
        for (i, _) in self.failed.iter().take(n).enumerate().filter(|(_, f)| **f) {
            let _ = write!(
                out,
                "<rect class=\"red\" x=\"{}%\" width=\"{}%\" height=\"100%\">{}</rect>",
                at((fl(i) + 0.1) / fl(n) * 100.0),
                at(80.0 / fl(n)),
                title(&format!("{}: failed", self.x[i]))
            );
        }
        out.push_str("</svg>");
        out
    }

    /// The detail table: a row a slot, a column a series; past four
    /// series, a row a slot with its total and its parts, largest first,
    /// in one cell (`slack 4, cli 2`), so it fits a phone.
    fn table(&self, series: &[(Series, Hue)]) -> Table {
        if series.len() > WIDE_SERIES {
            return self.narrow_table(series);
        }
        let mut t = Table::new(None).col(&self.x_head, Kind::Time);
        for (s, _) in series {
            t = t.col(if series.len() == 1 { "" } else { &s.name }, Kind::Num);
        }
        t.rows(self.x.iter().enumerate().map(|(i, x)| {
            series
                .iter()
                .fold(Row::new().cell(x.as_str()), |r, (s, _)| r.cell(self.unit.exact(s.at(i))))
        }))
    }

    fn narrow_table(&self, series: &[(Series, Hue)]) -> Table {
        let parts_head = series.iter().find_map(|(s, _)| match s.ent {
            Ent::Of(family) => Some(family.head()),
            _ => None,
        });
        let t = Table::new(None)
            .col(&self.x_head, Kind::Time)
            .col("Total", Kind::Num)
            .col(parts_head.unwrap_or("Parts"), Kind::Prose);
        t.rows(self.x.iter().enumerate().map(|(i, x)| {
            let mut parts: Vec<(&str, f64)> = series
                .iter()
                .map(|(s, _)| (s.name.as_str(), s.at(i)))
                .filter(|(_, v)| *v > 0.0)
                .collect();
            parts.sort_by(|a, b| b.1.total_cmp(&a.1));
            let total: f64 = parts.iter().map(|(_, v)| v).sum();
            let cell: Vec<String> =
                parts.iter().map(|(name, v)| format!("{name} {}", self.unit.exact(*v))).collect();
            Row::new().cell(x.as_str()).cell(self.unit.exact(total)).cell(cell.join(", "))
        }))
    }
}
