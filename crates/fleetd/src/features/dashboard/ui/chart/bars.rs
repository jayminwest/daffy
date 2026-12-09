//! Ranked bars (`fleetd/dashboard-design.md`, "Charts"): a count per name,
//! largest first, at most twelve rows (the caption then says `top 12 of
//! n`). The name is an identifier, the count a number; the parts (ok,
//! failed) stack in the bar, on its `rect.track`, the whole of the scale.
//! One name is nothing to compare: not drawn. A bar that is not zero is
//! at least 1 px long, a floor that raises the whole bar, its parts
//! keeping their shares.

use std::fmt::Write as _;

use super::{Ent, Frame, Hue, Unit, at, legend, title};
use crate::features::dashboard::ui::table::{Row, Table};
use crate::features::dashboard::ui::{Html, Kind};

/// The most rows.
const TOP: usize = 12;

/// The least length of a bar that is not zero, in percent of its track:
/// 1 px of the shortest track (64 px, `daffy.css`).
const MIN_W: f64 = 1.6;

/// A ranked bars chart: `Bars::new(Frame::new("Alerts by kind"),
/// Unit::Count).bar("model_down", vec![3.0]).render()`; with parts,
/// `.parts(&[("ok", Ent::Measure), ("failed", Ent::Failed)])` first and a
/// value a part in each bar.
pub(in crate::features::dashboard) struct Bars {
    frame: Frame,
    unit: Unit,
    parts: Vec<(String, Hue)>,
    rows: Vec<(String, Vec<f64>)>,
}

impl Bars {
    pub fn new(frame: Frame, unit: Unit) -> Self {
        Self { frame, unit, parts: vec![(String::new(), Hue::Blu)], rows: Vec::new() }
    }

    /// The parts of each bar, in stacking order (not entities of a family:
    /// status parts).
    pub fn parts(mut self, parts: &[(&str, Ent)]) -> Self {
        self.parts = parts.iter().map(|(n, e)| ((*n).to_owned(), Hue::of(*e))).collect();
        self
    }

    /// A bar: its name and a value a part.
    pub fn bar(mut self, name: &str, values: Vec<f64>) -> Self {
        self.rows.push((name.to_owned(), values));
        self
    }

    pub fn render(mut self) -> Html {
        let total = |v: &[f64]| v.iter().sum::<f64>();
        self.rows.retain(|(_, v)| total(v) > 0.0);
        match self.rows.len() {
            0 => return self.frame.none(),
            1 => return Html::default(),
            _ => {}
        }
        self.rows.sort_by(|a, b| total(&b.1).total_cmp(&total(&a.1)));
        let n = self.rows.len();
        self.rows.truncate(TOP);
        let suffix = if n > TOP { format!(", top {TOP} of {n}") } else { String::new() };
        let max = self.rows.first().map_or(1.0, |(_, v)| total(v));
        let mut plot = String::from("<div class=\"plot hbars\">");
        for (name, values) in &self.rows {
            let _ = write!(
                plot,
                "<span class=\"id\">{}</span><svg><rect class=\"track\" width=\"100%\" height=\"100%\">{}</rect>",
                Kind::Ident.render(name),
                title(&format!("{name}: {}", self.unit.exact(total(values))))
            );
            // Under the floor the whole bar is raised to it, each part by
            // its share.
            let scale = (MIN_W / (total(values) / max * 100.0)).max(1.0);
            let mut x = 0.0;
            for ((part, hue), v) in self.parts.iter().zip(values).filter(|(_, v)| **v > 0.0) {
                let w = v / max * 100.0 * scale;
                let label = if part.is_empty() {
                    format!("{name}: {}", self.unit.exact(*v))
                } else {
                    format!("{name}, {part}: {}", self.unit.exact(*v))
                };
                let _ = write!(
                    plot,
                    "<rect class=\"{}\" x=\"{}%\" width=\"{}%\" height=\"100%\">{}</rect>",
                    hue.class(),
                    at(x),
                    at(w),
                    title(&label)
                );
                x += w;
            }
            let _ =
                write!(plot, "</svg><span class=\"num\">{}</span>", self.unit.exact(total(values)));
        }
        plot.push_str("</div>");
        let names: Vec<(&str, Hue)> = self.parts.iter().map(|(n, h)| (n.as_str(), *h)).collect();
        let rows = self.rows.len();
        self.frame.render(&suffix, None, &legend(&names), &plot, Some((self.table(), rows)))
    }

    /// The detail table: a row a bar, a column a part.
    fn table(&self) -> Table {
        let mut t = Table::new(None).col("", Kind::Ident);
        for (part, _) in &self.parts {
            t = t.col(part, Kind::Num);
        }
        t.rows(self.rows.iter().map(|(name, values)| {
            (0..self.parts.len()).fold(Row::new().cell(name.as_str()), |r, i| {
                r.cell(self.unit.exact(values.get(i).copied().unwrap_or(0.0)))
            })
        }))
    }
}
