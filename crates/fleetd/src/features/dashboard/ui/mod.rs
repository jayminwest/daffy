//! The dashboard's components (`fleetd/dashboard-design.md`,
//! "Components"): the one place that writes their markup and class names.
//! A page says what its data is (each value's [`Kind`]) and gets HTML
//! back; the builder escapes the text, picks the element and the classes,
//! and sets how the value wraps. No builder takes a class name or a style
//! from a page.
//!
//! - [`Html`]: markup that is safe to put in a page; [`Value`]: a value
//!   for a builder, text (escaped here) or markup.
//! - [`Kind`]: the content kinds and their classes; [`clamp`]: a long
//!   prose or code value cut, the whole behind `details.more`.
//! - `table`: the data table; `kv`: the key-value list; [`two_pane`];
//!   `text`: the prose and code blocks; `json`: the JSON view; `log`:
//!   the log block; `notice`: notices and status lines; `tiles`: stat
//!   tiles; `block`: a section and its heading, shown wide, narrow or
//!   both; `filters`: the filter bar; `fields`: a form, a fieldset and
//!   the editor textarea; `control`: the controls in a form; `inline`: a link, a titled value,
//!   a word in a tone; `frame`: the page frame (header and menu) that
//!   `page::render` puts every page in.
//! - `chart`: the charts and the chart row, one builder per chart.
//! - `limits`: the settings the builders read (`dashboard.clamp_lines`,
//!   `dashboard.json_collapse`), from the request being rendered.
//!
//! The pages move onto these one at a time (plan pl-a3042e); until then the
//! builders a page does not use yet are only tested.

pub(super) mod block;
pub(super) mod chart;
pub(super) mod chat;
pub(super) mod chat_shell;
pub(super) mod control;
pub(super) mod feedback;
pub(super) mod fields;
pub(super) mod filters;
pub(crate) mod frame;
pub(super) mod inline;
pub(super) mod json;
pub(super) mod kv;
pub(crate) mod limits;
pub(super) mod log;
mod markdown;
pub(super) mod notice;
pub(super) mod table;
pub(super) mod text;
pub(super) mod tiles;

use std::fmt;
use std::fmt::Write as _;

use crate::html::escape;

pub(super) use self::text::{clamp, linked};

/// The rows a page of a table that holds prose, and of a version list
/// (`fleetd/dashboard-design.md`, "Paging"): `dashboard.page_rows`, or
/// `dashboard.page_events` when that is fewer.
pub(super) fn page_rows(settings: &crate::Settings) -> u32 {
    settings.page_rows.min(settings.page_events)
}

/// The longest identifier shown whole outside its own page.
const IDENT_MAX: usize = 48;

/// Markup that is safe to put in a page: built by a builder of this
/// module or by [`Html::text`]. Nothing outside the module makes one
/// (`check:dash-ui`), so a page has no way to put markup of its own in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Html(String);

impl Html {
    /// `s` escaped.
    pub fn text(s: &str) -> Self {
        Self(escape(s))
    }

    /// Markup the caller built and escaped: only this module and its
    /// builders make one this way.
    fn trusted(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// This markup, then `next`.
    #[must_use]
    pub fn then(mut self, next: &Self) -> Self {
        self.0.push_str(&next.0);
        self
    }

    /// This markup without the white space at its end: a block put
    /// inside a line of others.
    #[must_use]
    pub fn trim_end(&self) -> Self {
        Self(self.0.trim_end().to_owned())
    }

    /// `next` added after this markup: a pane built up block by block.
    pub fn push(&mut self, next: &Self) {
        self.0.push_str(&next.0);
    }
}

impl FromIterator<Html> for Html {
    /// The markups one after the other.
    fn from_iter<I: IntoIterator<Item = Html>>(iter: I) -> Self {
        Self(iter.into_iter().map(|h| h.0).collect())
    }
}

impl fmt::Display for Html {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<Html> for String {
    fn from(h: Html) -> Self {
        h.0
    }
}

/// A value for a builder: text, which the builder renders by its kind, or
/// markup (a link, a form), which it puts in as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Value {
    Text(String),
    Html(Html),
    /// No value: `-` in gray.
    Absent,
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Self::Text(s.to_owned())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Self {
        Self::Text(s)
    }
}

impl From<Html> for Value {
    fn from(h: Html) -> Self {
        Self::Html(h)
    }
}

impl<T: Into<Self>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        v.map_or(Self::Absent, Into::into)
    }
}

impl Value {
    /// The value's HTML as a value of `kind` in a key-value list.
    fn item(&self, kind: Kind) -> Html {
        match self {
            Self::Text(s) => kind.item(s),
            _ => self.render(kind),
        }
    }

    /// The value's HTML as a value of `kind` in a data table cell.
    fn cell(&self, kind: Kind) -> Html {
        match self {
            Self::Text(s) => kind.cell(s),
            _ => self.render(kind),
        }
    }

    /// The value's HTML as a value of `kind`.
    fn render(&self, kind: Kind) -> Html {
        match self {
            Self::Text(s) => kind.render(s),
            Self::Html(h) => h.clone(),
            Self::Absent => absent(),
        }
    }
}

/// The kind of a value (`fleetd/dashboard-design.md`, "Content kinds"):
/// it sets the class, so how the value wraps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// A name, path, sha, seq, version, id: never breaks; past 48
    /// characters its first 47 and `…`, the whole in `title`.
    Ident,
    /// A count, size, cost, duration: right-aligned, never breaks.
    Num,
    /// A timestamp or an age: never breaks.
    Time,
    /// A status word (`ok`, `granted`): never breaks.
    Status,
    /// Text: wraps at words, keeps its line breaks, clamped.
    Prose,
    /// TOML, a file, a command, a URL: wraps anywhere, clamped.
    Code,
}

impl Kind {
    /// The class of a cell or a `dd` of this kind. (A label is a `th` or a
    /// `dt`: the builders write those.)
    pub fn class(self) -> &'static str {
        match self {
            Self::Ident => "id",
            Self::Num => "num",
            Self::Time => "time",
            Self::Status => "st",
            Self::Prose => "prose",
            Self::Code => "code",
        }
    }

    /// `s` as a value of this kind: escaped; an identifier cut, prose and
    /// code clamped; JSON in prose a JSON view.
    pub fn render(self, s: &str) -> Html {
        match self {
            Self::Ident => ident(s),
            Self::Prose => text::prose_value(s, limits::current().clamp_lines),
            Self::Code => clamp(s, self),
            _ => text_or_absent(s),
        }
    }

    /// `s` as a value of this kind in a key-value list: as
    /// [`Self::render`], but code clamps as prose does
    /// (`dashboard.clamp_lines` lines or as many × 100 bytes), not four
    /// times that as a code block: a list often stands in a side pane.
    pub fn item(self, s: &str) -> Html {
        match self {
            Self::Code => text::clamp_lines(s, limits::current().clamp_lines),
            _ => self.render(s),
        }
    }

    /// `s` as a value of this kind in a data table cell: as [`Self::render`],
    /// but prose shows a third of `dashboard.clamp_lines` lines before
    /// `show all` ([`limits::Limits::cell_lines`]).
    pub fn cell(self, s: &str) -> Html {
        match self {
            Self::Prose => text::prose_value(s, limits::current().cell_lines()),
            _ => self.render(s),
        }
    }
}

/// An identifier: whole up to 48 characters, else its first 47 and `…`
/// with the whole in `title`.
fn ident(s: &str) -> Html {
    if s.chars().count() <= IDENT_MAX {
        return text_or_absent(s);
    }
    let head: String = s.chars().take(IDENT_MAX - 1).collect();
    Html(format!("<span title=\"{}\">{}…</span>", escape(s), escape(&head)))
}

/// `s` escaped, or the absent mark when `s` is `-`: a page's `-` for no
/// value reads the same everywhere.
pub(super) fn text_or_absent(s: &str) -> Html {
    if s == "-" { absent() } else { Html::text(s) }
}

/// An absent value: `-` in gray.
pub(super) fn absent() -> Html {
    Html::trusted("<span class=\"gray\">-</span>")
}

/// A block with nothing in it: one gray line, with the block's `id` so a
/// live patch finds it.
pub(super) fn empty(id: Option<&str>, text: &str) -> Html {
    Html(format!("<p{} class=\"gray\">{}</p>\n", id_attr(id), escape(text)))
}

/// ` id="…"`, or nothing.
fn id_attr(id: Option<&str>) -> String {
    id.map(|id| format!(" id=\"{}\"", escape(id))).unwrap_or_default()
}

/// Two panes (`fleetd/dashboard-design.md`, "Layouts"): `main` and the
/// side pane beside it when both fit, else under it. With an empty `side`,
/// one column. A pane is the builders' markup only: a page has no way to
/// put its own in.
pub(super) fn two_pane(main: &Html, side: &Html) -> Html {
    if side.is_empty() {
        return main.clone();
    }
    Html(format!(
        "<div class=\"cols\">\n<div class=\"grow\">\n{main}</div>\n<div class=\"fix\">\n{side}</div>\n</div>\n"
    ))
}

/// The Overview's cells ("Layouts", `cells`): `cells` as they are, one
/// [`block::section`] a primitive.
pub(super) fn cells(cells: &Html) -> Html {
    Html(format!("<div class=\"cells\">\n{cells}</div>\n"))
}

/// The pager under a paged list ("Paging"): how many of how many `noun`
/// it shows, then the links to the `newer` and the `older` page when
/// there are those.
pub(super) fn pager(
    shown: usize,
    total: usize,
    noun: &str,
    newer: Option<&str>,
    older: Option<&str>,
) -> Html {
    links(format!("<p class=\"pager\">{shown} of {total} {}.", escape(noun)), newer, older)
}

/// The pager under a paged list whose total is not known: only the links
/// to the `newer` and the `older` page; empty when there are neither.
pub(super) fn pager_links(newer: Option<&str>, older: Option<&str>) -> Html {
    if newer.is_none() && older.is_none() {
        return Html(String::new());
    }
    links(String::from("<p class=\"pager\">"), newer, older)
}

fn links(mut out: String, newer: Option<&str>, older: Option<&str>) -> Html {
    for (href, text) in [(newer, "newer"), (older, "older")] {
        if let Some(href) = href {
            let sep = if out.ends_with('>') { "" } else { " " };
            let _ = write!(out, "{sep}<a href=\"{}\">{text}</a>", escape(href));
        }
    }
    out.push_str("</p>\n");
    Html(out)
}

/// `n` bytes as the clamp and the JSON view say it: `812 B`, `4.1 KB`,
/// `2.0 MB` (1 KB = 1024 bytes).
pub(super) fn size(n: usize) -> String {
    const KB: usize = 1024;
    const MB: usize = 1024 * 1024;
    // Tenths, rounded; a size is never large enough to lose precision.
    let tenths = |unit: usize| (n * 10 + unit / 2) / unit;
    match n {
        n if n < KB => format!("{n} B"),
        n if n < MB => {
            let t = tenths(KB);
            format!("{}.{} KB", t / 10, t % 10)
        }
        _ => {
            let t = tenths(MB);
            format!("{}.{} MB", t / 10, t % 10)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_escapes_and_an_identifier_past_48_characters_is_cut_with_the_whole_in_its_title() {
        assert_eq!(Kind::Num.render("<1>").as_str(), "&lt;1&gt;");
        assert_eq!(Kind::Ident.render(&"a".repeat(48)).as_str(), "a".repeat(48));
        let long = format!("{}<", "b".repeat(48));
        assert_eq!(
            Kind::Ident.render(&long).as_str(),
            format!("<span title=\"{}&lt;\">{}…</span>", "b".repeat(48), "b".repeat(47))
        );
        assert_eq!(Kind::Prose.class(), "prose");
    }

    #[test]
    fn a_value_is_text_markup_or_absent() {
        assert_eq!(Value::from("<b>").render(Kind::Status).as_str(), "&lt;b&gt;");
        assert_eq!(
            Value::from(Html::trusted("<b>x</b>")).render(Kind::Status).as_str(),
            "<b>x</b>"
        );
        assert_eq!(Value::from(None::<&str>).render(Kind::Num), absent());
        // A page's `-` for no value is the absent mark too, in any short kind.
        assert_eq!(Value::from("-").render(Kind::Time), absent());
        assert_eq!(Value::from("-").cell(Kind::Ident), absent());
        assert_eq!(text_or_absent("-1").as_str(), "-1");
    }

    #[test]
    fn two_panes_stand_side_by_side_and_one_without_a_side_is_its_main() {
        let (main, side) = (Html::text("m"), Html::text("<s>"));
        assert_eq!(
            two_pane(&main, &side).as_str(),
            "<div class=\"cols\">\n<div class=\"grow\">\nm</div>\n<div class=\"fix\">\n&lt;s&gt;</div>\n</div>\n"
        );
        assert_eq!(two_pane(&main, &Html::default()), main);
        let joined: Html = [Html::text("a"), Html::text("<b>")].into_iter().collect();
        assert_eq!(joined.as_str(), "a&lt;b&gt;");
    }

    #[test]
    fn sizes_are_bytes_then_tenths_of_a_kilobyte_or_megabyte() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1024), "1.0 KB");
        assert_eq!(size(4200), "4.1 KB");
        assert_eq!(size(4096), "4.0 KB");
        assert_eq!(size(3 * 1024 * 1024 / 2), "1.5 MB");
    }

    #[test]
    fn a_pager_says_how_many_and_links_the_pages_there_are() {
        assert_eq!(
            pager(50, 166, "versions", None, Some("/h?before=117")).as_str(),
            "<p class=\"pager\">50 of 166 versions. <a href=\"/h?before=117\">older</a></p>\n"
        );
        assert_eq!(
            pager(16, 166, "versions", Some("/h?a=1&b=2"), None).as_str(),
            "<p class=\"pager\">16 of 166 versions. <a href=\"/h?a=1&amp;b=2\">newer</a></p>\n"
        );
    }

    #[test]
    fn an_empty_block_is_a_gray_line_with_its_id() {
        assert_eq!(
            empty(Some("grants"), "No <grants>.").as_str(),
            "<p id=\"grants\" class=\"gray\">No &lt;grants&gt;.</p>\n"
        );
        assert_eq!(empty(None, "None.").as_str(), "<p class=\"gray\">None.</p>\n");
    }
}
