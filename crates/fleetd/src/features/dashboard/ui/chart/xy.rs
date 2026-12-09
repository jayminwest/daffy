//! The line and the scatter (`fleetd/dashboard-design.md`, "Charts"). A
//! line is one value in step order, one series: a vertical rule marks an
//! event (a compaction); under it the first step, and the last with its
//! value. A scatter is two measures of one step, one hue half opaque so
//! that density shows, inside its plot: inset by [`INSET`], so no dot
//! crosses an axis. One point is nothing to compare: not drawn.

use std::fmt::Write as _;

use super::axis::labels;
use super::{Frame, GRID, Unit, at, fl, nice_top, title, yax};
use crate::features::dashboard::ui::table::{Row, Table};
use crate::features::dashboard::ui::{Html, Kind};
use crate::html::escape;

/// A line: `Line::new(Frame::new("Request bytes per model step"),
/// Unit::Bytes).point("step 41", 9120.0).rule(1, "compaction 40")`.
pub(in crate::features::dashboard) struct Line {
    frame: Frame,
    unit: Unit,
    points: Vec<(String, f64)>,
    rules: Vec<(usize, String)>,
}

impl Line {
    pub fn new(frame: Frame, unit: Unit) -> Self {
        Self { frame, unit, points: Vec::new(), rules: Vec::new() }
    }

    /// The next point: its name (`step 41`) and value.
    pub fn point(mut self, name: &str, v: f64) -> Self {
        self.points.push((name.to_owned(), v));
        self
    }

    /// A rule before point `i` (an index of the points): an event.
    pub fn rule(mut self, i: usize, name: &str) -> Self {
        self.rules.push((i, name.to_owned()));
        self
    }

    pub fn render(self) -> Html {
        match self.points.len() {
            0 => return self.frame.none(),
            1 => return Html::default(),
            _ => {}
        }
        let count = self.points.len();
        let top = nice_top(self.unit, self.points.iter().map(|p| p.1).fold(0.0, f64::max));
        let px = |i: usize| at(fl(i) / fl(count - 1) * 100.0);
        let py = |v: f64| at(100.0 - v.max(0.0) / top * 100.0);
        let mut svg = format!("<svg>{GRID}");
        for (i, name) in &self.rules {
            let xi = px((*i).min(count - 1));
            let _ = write!(
                svg,
                "<line class=\"gray\" x1=\"{xi}%\" x2=\"{xi}%\" y1=\"0\" y2=\"100%\">{}</line>",
                title(name)
            );
        }
        let exact = |(name, v): &(String, f64)| format!("{name}: {}", self.unit.exact(*v));
        for (i, pair) in self.points.windows(2).enumerate() {
            let (a, b) = (&pair[0], &pair[1]);
            // The first segment carries the first point too: every point
            // has a hover.
            let tip = if i == 0 { format!("{}, {}", exact(a), exact(b)) } else { exact(b) };
            let _ = write!(
                svg,
                "<line class=\"blu\" x1=\"{}%\" y1=\"{}%\" x2=\"{}%\" y2=\"{}%\">{}</line>",
                px(i),
                py(a.1),
                px(i + 1),
                py(b.1),
                title(&tip)
            );
        }
        svg.push_str("</svg>");
        let first = self.points.first().map(|p| p.0.as_str()).unwrap_or_default();
        let last = self.points.last().map(exact).unwrap_or_default();
        let plot = format!(
            "<div class=\"plot line\">{}{svg}<div class=\"xax\"><span class=\"id\">{}</span>\
             <span class=\"num\">{}</span></div></div>",
            yax(self.unit, top),
            escape(first),
            escape(&last)
        );
        let table = Table::new(None).col("", Kind::Ident).col("", Kind::Num).rows(
            self.points
                .iter()
                .map(|(name, v)| Row::new().cell(name.as_str()).cell(self.unit.exact(*v))),
        );
        self.frame.render("", None, "", &plot, Some((table, count)))
    }
}

/// A scatter: `Scatter::new(frame, ("Output tokens", Unit::Count),
/// ("Seconds", Unit::Secs)).point("step 41", 812.0, 9.4)`.
pub(in crate::features::dashboard) struct Scatter {
    frame: Frame,
    x: (String, Unit),
    y: (String, Unit),
    points: Vec<(String, f64, f64)>,
}

impl Scatter {
    /// A scatter of `y` against `x`, each a measure's name and unit.
    pub fn new(frame: Frame, x: (&str, Unit), y: (&str, Unit)) -> Self {
        Self { frame, x: (x.0.to_owned(), x.1), y: (y.0.to_owned(), y.1), points: Vec::new() }
    }

    /// A point: its name (`step 41`), its x and its y.
    pub fn point(mut self, name: &str, x: f64, y: f64) -> Self {
        self.points.push((name.to_owned(), x, y));
        self
    }

    pub fn render(self) -> Html {
        match self.points.len() {
            0 => return self.frame.none(),
            1 => return Html::default(),
            _ => {}
        }
        let (xu, yu) = (self.x.1, self.y.1);
        let xtop = nice_top(xu, self.points.iter().map(|p| p.1).fold(0.0, f64::max));
        let ytop = nice_top(yu, self.points.iter().map(|p| p.2).fold(0.0, f64::max));
        let mut svg = format!("<svg>{SCAT_GRID}");
        for (name, x, y) in &self.points {
            let _ = write!(
                svg,
                "<circle class=\"blu\" cx=\"{}%\" cy=\"{}%\" r=\"3\">{}</circle>",
                at(inset(x.max(0.0) / xtop)),
                at(100.0 - inset(y.max(0.0) / ytop)),
                title(&format!(
                    "{name}: {} {}, {} {}",
                    self.x.0,
                    xu.exact(*x),
                    self.y.0,
                    yu.exact(*y)
                ))
            );
        }
        svg.push_str("</svg>");
        let mut xax = String::from("<div class=\"xax\">");
        for l in labels(xu, xtop).iter().rev() {
            let _ = write!(xax, "<span class=\"num\">{}</span>", escape(l));
        }
        xax.push_str("</div>");
        let plot = format!("<div class=\"plot scat\">{}{svg}{xax}</div>", yax(yu, ytop));
        let table = Table::new(None)
            .col("", Kind::Ident)
            .col(&self.x.0, Kind::Num)
            .col(&self.y.0, Kind::Num)
            .rows(self.points.iter().map(|(name, x, y)| {
                Row::new().cell(name.as_str()).cell(xu.exact(*x)).cell(yu.exact(*y))
            }));
        let n = self.points.len();
        self.frame.render("", None, "", &plot, Some((table, n)))
    }
}

/// The inset of a scatter's plot, in percent of its box on each side: a
/// dot (3 px) at 0 or at the top stays inside the well down to a plot of
/// 100 px.
const INSET: f64 = 3.0;

/// A share (0 to 1) of a scatter's axis as a percent of its box, inset.
fn inset(share: f64) -> f64 {
    INSET + share.clamp(0.0, 1.0) * (100.0 - 2.0 * INSET)
}

/// A scatter's grid, inset as its dots are: the top, the half and the
/// base, and the half of x.
const SCAT_GRID: &str = "<line x1=\"0\" x2=\"100%\" y1=\"3%\" y2=\"3%\"/>\
    <line x1=\"0\" x2=\"100%\" y1=\"50%\" y2=\"50%\"/>\
    <line x1=\"0\" x2=\"100%\" y1=\"97%\" y2=\"97%\"/>\
    <line x1=\"50%\" x2=\"50%\" y1=\"0\" y2=\"100%\"/>";
