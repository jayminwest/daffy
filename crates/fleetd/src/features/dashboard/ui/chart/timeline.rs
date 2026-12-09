//! The timeline (`fleetd/dashboard-design.md`, "Charts"): spans and
//! events on one time axis, a lane per agent or per kind of event. A span
//! is at least 2 px wide: its width is never written as zero, and
//! `daffy.css` strokes it 2 px in its own color, which no percent shrinks.
//! Kinds differ by shape (bar, thin bar, dot, ring, square, tick) before
//! they differ by color. Past two days the axis is whole UTC days, a label
//! centered on each labeled day between its day lines (00:00 UTC), as a
//! columns chart of the same days labels its slots. A mark that stands for
//! one event links to its page.

use std::fmt::Write as _;

use daffy_core::fleet::dashboard::charts::DAY_MS;

use super::{Ent, Frame, Hue, MAX_X, at, fl, legend_of, name_title, title, xax};
use crate::features::dashboard::ui::{Html, Kind};
use crate::html::escape;

/// The most day lines drawn: past that they would be a gray wash.
const MAX_DAY_LINES: i64 = 62;

/// The least width of a span written, in percent: above zero, so the
/// span is drawn (SVG draws no rect of width 0, stroke and all).
const MIN_W: f64 = 0.0001;

/// An axis of at most this long is in hours (`14:30`); past it, whole days.
const HOURS: i64 = 2 * DAY_MS;

/// The shape of a kind of mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::features::dashboard) enum Shape {
    /// A span, the lane's height (working).
    Bar,
    /// A span, a third of it (paused, down).
    Thin,
    Dot,
    Ring,
    Square,
    /// A line across the lane (a start, a load).
    Tick,
}

/// One mark: a span (`from` to `to`) or an event (`at`), its kind (an
/// index of [`Timeline::kind`]) and its hover.
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) struct Mark {
    kind: usize,
    from: i64,
    to: Option<i64>,
    title: String,
    href: Option<String>,
}

impl Mark {
    /// A span of kind `kind`, `from` to `to` (ms).
    pub fn span(kind: usize, from: i64, to: i64, title: &str) -> Self {
        Self { kind, from, to: Some(to), title: title.to_owned(), href: None }
    }

    /// An event of kind `kind` at `at` (ms).
    pub fn at(kind: usize, at: i64, title: &str) -> Self {
        Self { kind, from: at, to: None, title: title.to_owned(), href: None }
    }

    /// The event's page.
    pub fn href(mut self, href: &str) -> Self {
        self.href = Some(href.to_owned());
        self
    }
}

/// A timeline from `from` to `to` (ms): `Timeline::new(frame, from, to)
/// .kind("working", Shape::Bar, Ent::Measure).lane("pm", vec![Mark::span(0,
/// a, b, "working 12:00-12:40")]).render()`.
pub(in crate::features::dashboard) struct Timeline {
    frame: Frame,
    from: i64,
    to: i64,
    kinds: Vec<(String, Shape, Hue)>,
    lanes: Vec<(String, Vec<Mark>)>,
}

impl Timeline {
    /// Past two days the axis widens to whole UTC days: `from` back to
    /// its day's 00:00, `to` on to the next.
    pub fn new(frame: Frame, from: i64, to: i64) -> Self {
        let to = to.max(from + 1);
        let (from, to) = if to - from > HOURS {
            (from.div_euclid(DAY_MS) * DAY_MS, (to + DAY_MS - 1).div_euclid(DAY_MS) * DAY_MS)
        } else {
            (from, to)
        };
        Self { frame, from, to, kinds: Vec::new(), lanes: Vec::new() }
    }

    /// A kind of mark: its name, shape and color. Kinds are numbered from 0
    /// in the order given.
    pub fn kind(mut self, name: &str, shape: Shape, ent: Ent) -> Self {
        self.kinds.push((name.to_owned(), shape, Hue::of(ent)));
        self
    }

    /// A lane: its name and its marks.
    pub fn lane(mut self, name: &str, marks: Vec<Mark>) -> Self {
        self.lanes.push((name.to_owned(), marks));
        self
    }

    pub fn render(self) -> Html {
        if self.lanes.iter().all(|(_, m)| m.is_empty()) {
            return self.frame.none();
        }
        let days = self.day_lines();
        let mut plot = String::from("<div class=\"plot tl\">");
        for (name, marks) in &self.lanes {
            let _ = write!(
                plot,
                "<div class=\"lane\"><span class=\"id\"{}>{}</span><svg>{days}",
                name_title(name),
                Kind::Ident.render(name)
            );
            for m in marks {
                plot.push_str(&self.mark(m));
            }
            plot.push_str("</svg></div>");
        }
        plot.push_str(&xax(&self.slots(), false));
        plot.push_str("</div>");
        let mut used: Vec<usize> =
            self.lanes.iter().flat_map(|(_, m)| m.iter().map(|m| m.kind)).collect();
        used.sort_unstable();
        used.dedup();
        let names: Vec<(&str, String)> = used
            .iter()
            .filter_map(|&k| self.kinds.get(k))
            .map(|(n, shape, hue)| (n.as_str(), swatch(*shape, *hue)))
            .collect();
        self.frame.render("", None, &legend_of(&names), &plot, None)
    }

    /// `t` in percent of the axis, 0 to 100.
    fn x(&self, t: i64) -> f64 {
        let span = i64::max(self.to - self.from, 1);
        (fl(usize::try_from(t.clamp(self.from, self.to) - self.from).unwrap_or(0))
            / fl(usize::try_from(span).unwrap_or(1)))
            * 100.0
    }

    /// One mark as SVG, in its link if it has one.
    fn mark(&self, m: &Mark) -> String {
        let Some((_, shape, hue)) = self.kinds.get(m.kind) else {
            return String::new();
        };
        let (left, tip) = (self.x(m.from), title(&m.title));
        let svg = match (shape, m.to) {
            (Shape::Bar | Shape::Thin, Some(to)) => {
                draw(*shape, *hue, (left, self.x(to) - left), &tip)
            }
            // An event of a span's kind: a dot.
            (Shape::Bar | Shape::Thin, None) => draw(Shape::Dot, *hue, (left, 0.0), &tip),
            _ => draw(*shape, *hue, (left, 0.0), &tip),
        };
        match &m.href {
            Some(href) => format!("<a href=\"{}\">{svg}</a>", escape(href)),
            None => svg,
        }
    }

    /// A line at each 00:00 UTC inside the axis (none past 62 days).
    fn day_lines(&self) -> String {
        let first = self.from.div_euclid(DAY_MS) + 1;
        let last = (self.to - 1).div_euclid(DAY_MS);
        if last - first + 1 > MAX_DAY_LINES {
            return String::new();
        }
        (first..=last).fold(String::new(), |mut out, d| {
            let x = at(self.x(d * DAY_MS));
            let _ = write!(out, "<line x1=\"{x}%\" x2=\"{x}%\" y1=\"0\" y2=\"100%\"/>");
            out
        })
    }

    /// The slots of the time axis and their labels: past two days a slot
    /// a UTC day (`12-04`); else seven equal slots, each the time at its
    /// middle (`14:30`).
    fn slots(&self) -> Vec<String> {
        let span = self.to - self.from;
        if span > HOURS {
            return (self.from.div_euclid(DAY_MS)..self.to.div_euclid(DAY_MS))
                .map(|d| mmdd(d * DAY_MS))
                .collect();
        }
        let k = i64::try_from(MAX_X).unwrap_or(7);
        (0..k).map(|j| hhmm(self.from + span * (2 * j + 1) / (2 * k))).collect()
    }
}

/// One mark of `shape` in `hue`: a span from `left` percent of the box,
/// `width` percent wide; another shape at `left`. `tip` is its `title`.
fn draw(shape: Shape, hue: Hue, (left, width): (f64, f64), tip: &str) -> String {
    let (cls, x) = (hue.class(), at(left));
    match shape {
        Shape::Bar | Shape::Thin => {
            let (top, high) = if shape == Shape::Bar { ("10", "80") } else { ("35", "30") };
            let width = span_width(width);
            format!(
                "<rect class=\"{cls}\" x=\"{x}%\" width=\"{width}%\" y=\"{top}%\" height=\"{high}%\">{tip}</rect>"
            )
        }
        Shape::Ring => format!(
            "<circle class=\"{cls}\" fill-opacity=\"0\" cx=\"{x}%\" cy=\"50%\" r=\"3.5\">{tip}</circle>"
        ),
        Shape::Square => format!(
            "<rect class=\"{cls}\" x=\"{x}%\" y=\"50%\" width=\"7\" height=\"7\" \
             transform=\"translate(-3.5 -3.5)\">{tip}</rect>"
        ),
        Shape::Tick => format!(
            "<line class=\"{cls}\" x1=\"{x}%\" x2=\"{x}%\" y1=\"0\" y2=\"100%\">{tip}</line>"
        ),
        Shape::Dot => {
            format!("<circle class=\"{cls}\" cx=\"{x}%\" cy=\"50%\" r=\"3\">{tip}</circle>")
        }
    }
}

/// A span's `width` attribute, in percent: two decimals, but a span
/// narrower than that keeps enough of them to stay above zero.
fn span_width(w: f64) -> String {
    if w >= 0.01 { at(w) } else { format!("{:.4}", w.max(MIN_W)) }
}

/// A kind's legend swatch: its shape in its hue, a span across the
/// swatch and another shape in its middle, so kinds that share a hue
/// still differ.
fn swatch(shape: Shape, hue: Hue) -> String {
    let at = if matches!(shape, Shape::Bar | Shape::Thin) { (0.0, 100.0) } else { (50.0, 0.0) };
    format!("<svg>{}</svg>", draw(shape, hue, at, ""))
}

/// `14:30` UTC.
fn hhmm(t: i64) -> String {
    let m = t.rem_euclid(DAY_MS) / 60_000;
    format!("{:02}:{:02}", m / 60, m % 60)
}

/// `12-04` UTC.
fn mmdd(t: i64) -> String {
    let day = daffy_core::fleet::dashboard::charts::Day(t.div_euclid(DAY_MS)).to_string();
    day.get(5..).unwrap_or(&day).to_owned()
}
