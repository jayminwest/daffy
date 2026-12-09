//! The segmented bar and the meter (`fleetd/dashboard-design.md`,
//! "Charts"). A segmented bar is the parts of one whole, now: a part shows
//! its percent when it is wide enough (8% of the bar, 28 px of a phone's).
//! One part is nothing to compare: not drawn. A meter is a value against a
//! limit: amber from 80% of the limit, red from 100%; a share meter (a
//! rate where more is no warning) is always blue. A stat tile draws the
//! bar alone ([`bar`]) and the meters.

use std::fmt::Write as _;

use super::{Ent, Frame, Hue, Series, Unit, at, legend, palette, title};
use crate::features::dashboard::ui::table::{Row, Table};
use crate::features::dashboard::ui::{Html, Kind};
use crate::html::escape;

/// The least share of the bar, in percent, whose part shows its percent.
const LABEL_MIN: f64 = 8.0;

/// A segmented bar, and under it any meters of the same whole, in one
/// `div.meters` so their labels are one column and their bars start level:
/// `Segments::new(Frame::new("Request now, bytes"), Unit::Bytes)
/// .part("tools", Ent::Of(Family::Part), 41_000.0).meter("to compact_at",
/// 88_000.0, 120_000.0, Unit::Count)`.
pub(in crate::features::dashboard) struct Segments {
    frame: Frame,
    unit: Unit,
    parts: Vec<Series>,
    meters: Vec<(String, f64, f64, Unit)>,
}

impl Segments {
    pub fn new(frame: Frame, unit: Unit) -> Self {
        Self { frame, unit, parts: Vec::new(), meters: Vec::new() }
    }

    /// A part: its name, what it stands for and its value.
    pub fn part(mut self, name: &str, ent: Ent, v: f64) -> Self {
        self.parts.push(Series::new(name, ent, vec![v]));
        self
    }

    /// A meter under the bar: its name (`to compact_at`), the value and
    /// the limit.
    pub fn meter(mut self, name: &str, v: f64, limit: f64, unit: Unit) -> Self {
        self.meters.push((name.to_owned(), v, limit, unit));
        self
    }

    pub fn render(mut self) -> Html {
        let parts = drawn(std::mem::take(&mut self.parts));
        if parts.len() < 2 && self.meters.is_empty() {
            let total: f64 = parts.iter().map(|(s, _)| s.at(0)).sum();
            return if total > 0.0 { Html::default() } else { self.frame.none() };
        }
        let mut plot = if parts.len() >= 2 { seg(&parts, self.unit) } else { String::new() };
        if !self.meters.is_empty() {
            plot.push_str("<div class=\"meters\">");
            for (name, v, limit, unit) in &self.meters {
                let _ =
                    write!(plot, "<div class=\"meter\"><span class=\"id\">{}</span>", escape(name));
                plot.push_str(meter(name, *v, *limit, *unit).as_str());
                plot.push_str("</div>");
            }
            plot.push_str("</div>");
        }
        let names: Vec<(&str, Hue)> = parts.iter().map(|(s, h)| (s.name.as_str(), *h)).collect();
        let table = Table::new(None).col("", Kind::Ident).col("", Kind::Num).rows(
            parts
                .iter()
                .map(|(s, _)| Row::new().cell(s.name.as_str()).cell(self.unit.exact(s.at(0)))),
        );
        let n = parts.len();
        self.frame.render("", None, &legend(&names), &plot, Some((table, n)))
    }
}

/// The parts with a value, with their hues.
fn drawn(parts: Vec<Series>) -> Vec<(Series, Hue)> {
    palette(parts).into_iter().filter(|(s, _)| s.at(0) > 0.0).collect()
}

/// The bar of `parts` (two or more, each with a value): `div.plot.seg`.
fn seg(parts: &[(Series, Hue)], unit: Unit) -> String {
    let total: f64 = parts.iter().map(|(s, _)| s.at(0)).sum();
    let mut plot = String::from("<div class=\"plot seg\"><svg>");
    let mut x = 0.0;
    for (s, hue) in parts {
        let v = s.at(0);
        let w = v / total * 100.0;
        let pct = format!("{w:.0}%");
        let _ = write!(
            plot,
            "<rect class=\"{}\" x=\"{}%\" width=\"{}%\" height=\"100%\">{}</rect>",
            hue.class(),
            at(x),
            at(w),
            title(&format!("{}: {} ({pct})", s.name, unit.exact(v)))
        );
        if w >= LABEL_MIN {
            let _ = write!(
                plot,
                "<text class=\"num\" x=\"{}%\" y=\"50%\">{pct}</text>",
                at(x + w / 2.0)
            );
        }
        x += w;
    }
    plot.push_str("</svg></div>");
    plot
}

/// A segmented bar alone, for a stat tile: its legend and the bar, with no
/// frame. Fewer than two parts with a value: nothing.
pub(in crate::features::dashboard) fn bar(parts: Vec<Series>, unit: Unit) -> Html {
    let parts = drawn(parts);
    if parts.len() < 2 {
        return Html::default();
    }
    let names: Vec<(&str, Hue)> = parts.iter().map(|(s, h)| (s.name.as_str(), *h)).collect();
    Html::trusted(format!("{}{}", legend(&names), seg(&parts, unit)))
}

/// A meter: `v` against `limit`, the bar `--blu`, amber (`mw`) from 80%
/// of the limit and red (`mb`) from 100%; the track and the bar have the
/// `title` `<name>: <v> of <limit> (<pct>)`. No limit: nothing.
pub(in crate::features::dashboard) fn meter(name: &str, v: f64, limit: f64, unit: Unit) -> Html {
    if limit <= 0.0 {
        return Html::default();
    }
    let share = v.max(0.0) / limit * 100.0;
    let class = match share {
        s if s >= 100.0 => "mb",
        s if s >= 80.0 => "mw",
        _ => "blu",
    };
    let t = format!("{name}: {} of {} ({share:.0}%)", unit.exact(v), unit.exact(limit));
    track(class, share, &t)
}

/// A meter of a share where more is no warning (a cache hit rate): `rate`
/// from 0 to 1, always `--blu`, its `title` `<name>: <pct>`.
pub(in crate::features::dashboard) fn share(name: &str, rate: f64) -> Html {
    let share = rate.clamp(0.0, 1.0) * 100.0;
    track("blu", share, &format!("{name}: {share:.0}%"))
}

/// The track (`rect.track`) and the bar of a meter, `share` percent of
/// it (at most 100).
fn track(class: &str, share: f64, text: &str) -> Html {
    let t = title(text);
    Html::trusted(format!(
        "<svg class=\"plot meter\"><rect class=\"track\" width=\"100%\" height=\"100%\">{t}</rect>\
         <rect class=\"{class}\" width=\"{}%\" height=\"100%\">{t}</rect></svg>",
        at(share.min(100.0))
    ))
}
