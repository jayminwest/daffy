//! The charts (`fleetd/dashboard-design.md`, "Charts" and "Chart
//! colors"): one builder per chart, markup drawn by `daffy.css` with no
//! script (L8). A page gives the series, each with its name and what it
//! stands for ([`Ent`]); the builder picks the scale, the labels, the hue,
//! the `title` of every mark and the detail table.
//!
//! The marks of a plot are one `svg` with no `viewBox`: every place and
//! size is an SVG attribute in percent of the box, or in px for what must
//! not stretch (a column's 24 px, a dot), so the plot stretches to its box
//! while strokes and dots keep their size. The module writes no `style`
//! attribute, which the page's `Content-Security-Policy` blocks (L9).
//!
//! - [`Frame`]: `figure.chart` (caption, legend, plot, detail table in a
//!   clamp, its footer), `figure.chart.mini` on the Overview; [`row`]: the
//!   chart row, its spans packed into full lines.
//! - [`Series`], [`Ent`], [`Family`]: a series and its hue, the same on
//!   every page; past eight of a family the smallest fold into `other`.
//! - [`Unit`]: how a value reads in a `title` and on an axis; `axis`:
//!   the round top, the y labels and the x labels under their slots.
//! - `columns`, `bars` (ranked bars), `heat` (heatmap), `timeline`,
//!   `xy` (line and scatter), `parts` (segmented bar and meter), `spark`;
//!   `range`: the range line of a page with charts.

mod axis;
pub(in crate::features::dashboard) mod bars;
pub(in crate::features::dashboard) mod columns;
#[cfg(test)]
mod geometry_tests;
pub(in crate::features::dashboard) mod heat;
pub(in crate::features::dashboard) mod parts;
pub(in crate::features::dashboard) mod range;
mod row;
pub(in crate::features::dashboard) mod spark;
#[cfg(test)]
mod tests;
pub(in crate::features::dashboard) mod timeline;
pub(in crate::features::dashboard) mod xy;

pub(in crate::features::dashboard) use row::row;

use std::fmt::Write as _;

use self::axis::{GRID, nice_top, xax, yax};
use super::table::Table;
use super::{Html, size};
use crate::html::escape;

/// The most series of a family that keep a hue.
const HUES: usize = 8;

/// The most x labels of a plot; on a phone every other one is hidden.
const MAX_X: usize = 7;

/// The family of an entity: it fixes the hue of each of its names
/// ("Chart colors").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::features::dashboard) enum Family {
    /// The kind of token.
    Token,
    /// The source of an inbox item (its family: `slack`, not `slack:C1`).
    Source,
    /// The actor of a fleet event (its family).
    Actor,
    /// The part of a model request.
    Part,
}

impl Family {
    /// The head of a detail table's column of the family's names.
    fn head(self) -> &'static str {
        match self {
            Self::Token => "Token",
            Self::Source => "Source",
            Self::Actor => "Actor",
            Self::Part => "Part",
        }
    }

    /// The names whose hue is fixed, `k1` first. Another name takes the
    /// first hue none of these holds.
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Token => &["cache read", "cache write", "input", "output"],
            Self::Source => {
                &["system", "cli", "tool", "timer", "slack", "dashboard", "subsession", "subagent"]
            }
            Self::Actor => &["dashboard", "operator", "cli", "agent", "fleetd"],
            Self::Part => &["tools", "identity", "state", "handoff", "tail", "envelope"],
        }
    }
}

/// What a series or a mark stands for, which sets its color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::features::dashboard) enum Ent {
    /// The measure: `--blu`.
    Measure,
    /// The neutral part (deferred, down, `other`): `--gray`.
    Neutral,
    /// Failed, an alert: `--red`.
    Failed,
    /// Paused, near a limit: `--amb`.
    Paused,
    /// An entity of a family: its categorical hue.
    Of(Family),
}

/// A mark's color: its class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hue {
    Blu,
    Gray,
    Red,
    Amb,
    /// `k1` to `k8`: 0 to 7.
    K(usize),
}

impl Hue {
    fn class(self) -> &'static str {
        const K: [&str; HUES] = ["k1", "k2", "k3", "k4", "k5", "k6", "k7", "k8"];
        match self {
            Self::Blu => "blu",
            Self::Gray => "gray",
            Self::Red => "red",
            Self::Amb => "amb",
            Self::K(i) => K.get(i).copied().unwrap_or("gray"),
        }
    }

    /// The hue of a series or mark that is not an entity of a family.
    fn of(ent: Ent) -> Self {
        match ent {
            Ent::Measure => Self::Blu,
            Ent::Neutral | Ent::Of(_) => Self::Gray,
            Ent::Failed => Self::Red,
            Ent::Paused => Self::Amb,
        }
    }
}

/// One series: a value per x (per day, per call, per part).
#[derive(Debug, Clone, PartialEq)]
pub(in crate::features::dashboard) struct Series {
    name: String,
    ent: Ent,
    values: Vec<f64>,
}

impl Series {
    pub fn new(name: &str, ent: Ent, values: Vec<f64>) -> Self {
        Self { name: name.to_owned(), ent, values }
    }

    /// A series of counts.
    pub fn counts(name: &str, ent: Ent, values: &[u64]) -> Self {
        Self::new(name, ent, values.iter().map(|&v| num(v)).collect())
    }

    fn total(&self) -> f64 {
        self.values.iter().sum()
    }

    fn at(&self, i: usize) -> f64 {
        self.values.get(i).copied().unwrap_or(0.0)
    }
}

/// `v` as a chart value.
#[expect(clippy::cast_precision_loss, reason = "a chart value: past 2^53 a mark is the same")]
pub(in crate::features::dashboard) fn num(v: u64) -> f64 {
    v as f64
}

/// An index or a count as a chart value.
fn fl(n: usize) -> f64 {
    num(u64::try_from(n).unwrap_or(u64::MAX))
}

/// The series with their hues. The series of a family keep their fixed
/// hue (another name the first free one); past eight, or with no hue
/// left, the smallest fold into one `other`, last and gray.
fn palette(series: Vec<Series>) -> Vec<(Series, Hue)> {
    let mut ranked: Vec<usize> = (0..series.len()).collect();
    ranked.sort_by(|&a, &b| series[b].total().total_cmp(&series[a].total()));
    let mut keep = vec![false; series.len()];
    let mut taken = [false; HUES];
    let mut hues = vec![Hue::Gray; series.len()];
    let mut kept_of_family = 0;
    for &i in &ranked {
        let s = &series[i];
        let Ent::Of(family) = s.ent else {
            keep[i] = true;
            hues[i] = Hue::of(s.ent);
            continue;
        };
        if kept_of_family == HUES {
            continue;
        }
        let names = family.names();
        let fixed = names.iter().position(|n| *n == s.name).filter(|&k| !taken[k]);
        let free = || (0..HUES).find(|&k| !taken[k] && k >= names.len());
        if let Some(k) = fixed.or_else(free) {
            taken[k] = true;
            keep[i] = true;
            hues[i] = Hue::K(k);
            kept_of_family += 1;
        }
    }
    let mut other: Option<Series> = None;
    let mut out = Vec::with_capacity(series.len());
    for (i, s) in series.into_iter().enumerate() {
        if keep[i] {
            out.push((s, hues[i]));
            continue;
        }
        let o = other.get_or_insert_with(|| Series::new("other", Ent::Neutral, Vec::new()));
        if o.values.len() < s.values.len() {
            o.values.resize(s.values.len(), 0.0);
        }
        for (a, b) in o.values.iter_mut().zip(&s.values) {
            *a += b;
        }
    }
    out.extend(other.map(|o| (o, Hue::Gray)));
    out
}

/// How a value reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::features::dashboard) enum Unit {
    /// Steps, items, tokens: `12,345`; on an axis `12.3k`.
    Count,
    /// `4.1 KB`.
    Bytes,
    /// US dollars: `$0.0123`, `$12.34`.
    Usd,
    /// Seconds: `1.2 s`.
    Secs,
}

impl Unit {
    /// The exact value, for a `title` and a detail table.
    pub fn exact(self, v: f64) -> String {
        match self {
            Self::Count => grouped(v),
            Self::Bytes => size(whole(v)),
            Self::Usd if v.abs() < 1.0 => format!("${v:.4}"),
            Self::Usd => format!("${v:.2}"),
            Self::Secs => format!("{v:.1} s"),
        }
    }

    /// The value on an axis: short.
    fn short(self, v: f64) -> String {
        match self {
            Self::Count if v >= 1e6 => format!("{}M", trim(v / 1e6, 1)),
            Self::Count if v >= 1e3 => format!("{}k", trim(v / 1e3, 1)),
            Self::Count => trim(v, 1),
            Self::Bytes => size(whole(v)).replace(".0 ", " "),
            Self::Usd => format!("${}", trim(v, 4)),
            Self::Secs => format!("{} s", trim(v, 1)),
        }
    }
}

/// `v` rounded to a whole, at least 0.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a rounded chart value, at least 0; past usize it saturates"
)]
fn whole(v: f64) -> usize {
    v.max(0.0).round() as usize
}

/// `v` with at most `places` decimals, no trailing zeros.
fn trim(v: f64, places: usize) -> String {
    let s = format!("{v:.places$}");
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_owned() } else { s }
}

/// `v` rounded, with a comma every three digits.
fn grouped(v: f64) -> String {
    let digits = whole(v).to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A number for an SVG attribute: two decimals.
fn at(v: f64) -> String {
    format!("{v:.2}")
}

/// The most characters of a heatmap or timeline row name on a phone
/// (`daffy.css` cuts it there with an ellipsis).
const NAME_PHONE: usize = 20;

/// The ` title` attribute of a row name a phone cuts: the whole name.
fn name_title(name: &str) -> String {
    if name.chars().count() > NAME_PHONE {
        format!(" title=\"{}\"", escape(name))
    } else {
        String::new()
    }
}

/// `<title>`: a mark's hover.
fn title(text: &str) -> String {
    format!("<title>{}</title>", escape(text))
}

/// A legend: a swatch and a name a series; nothing for one series.
fn legend(items: &[(&str, Hue)]) -> String {
    let items: Vec<(&str, String)> = items
        .iter()
        .map(|(name, hue)| (*name, format!("<i class=\"{}\"></i>", hue.class())))
        .collect();
    legend_of(&items)
}

/// A legend of swatches given as markup (a timeline's shapes), each with
/// its name; nothing for one series.
fn legend_of(items: &[(&str, String)]) -> String {
    if items.len() < 2 {
        return String::new();
    }
    let mut out = String::from("<div class=\"legend\">");
    for (name, swatch) in items {
        let _ = write!(out, "<span>{swatch}{}</span>", escape(name));
    }
    out.push_str("</div>");
    out
}

/// The frame of a chart: `figure.chart` with its caption, and on the
/// Overview `figure.chart.mini` (one caption line and the plot).
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) struct Frame {
    title: String,
    mini: bool,
    span: u8,
    detail: bool,
}

impl Frame {
    /// A chart titled `title` (the measure; its unit when the marks do not
    /// say it), six of the row's twelve columns wide.
    pub fn new(title: &str) -> Self {
        Self { title: title.to_owned(), mini: false, span: 6, detail: false }
    }

    /// The Overview's small chart: no legend, no note, no detail table.
    pub fn mini(mut self) -> Self {
        self.mini = true;
        self
    }

    /// The columns of the row it spans: 3 to 12.
    pub fn span(mut self, n: u8) -> Self {
        self.span = n.clamp(3, 12);
        self
    }

    /// With the detail table, in a clamp: only when the page shows those
    /// rows nowhere else ("Text", rule 2).
    pub fn detail(mut self) -> Self {
        self.detail = true;
        self
    }

    fn open(&self, suffix: &str, note: Option<&str>) -> String {
        let (class, span) = if self.mini {
            (" mini", String::new())
        } else {
            ("", format!(" data-span=\"{}\"", self.span))
        };
        let note = match note {
            Some(n) if !self.mini => format!(" <span class=\"small gray\">{}</span>", escape(n)),
            _ => String::new(),
        };
        format!(
            "<figure class=\"chart{class}\"{span}><figcaption>{}{}{note}</figcaption>",
            escape(&self.title),
            escape(suffix)
        )
    }

    /// The figure: caption (the title, `suffix`, the note), the legend,
    /// the plot; then the detail table if asked for, named by its title,
    /// as the figure's footer: its last child, so a table is never placed
    /// apart from its chart. Open, its figure takes the whole row.
    fn render(
        &self,
        suffix: &str,
        note: Option<&str>,
        legend: &str,
        plot: &str,
        table: Option<(Table, usize)>,
    ) -> Html {
        let mut out = self.open(suffix, note);
        if !self.mini {
            out.push_str(legend);
        }
        out.push_str(plot);
        if let Some((t, n)) = table.filter(|_| self.detail && !self.mini) {
            let _ = write!(
                out,
                "<details class=\"more\"><summary>{}: show table ({})</summary>{}</details>",
                escape(&self.title),
                rows(n),
                t.render()
            );
        }
        out.push_str("</figure>\n");
        Html::trusted(out)
    }

    /// The figure of a chart with no data in the range: one gray line.
    fn none(&self) -> Html {
        Html::trusted(format!(
            "{}<p class=\"gray\">None in range.</p></figure>\n",
            self.open("", None)
        ))
    }
}

/// `1 row`, `n rows`.
fn rows(n: usize) -> String {
    if n == 1 { "1 row".to_owned() } else { format!("{n} rows") }
}
