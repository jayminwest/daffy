//! Notices and status lines (`fleetd/dashboard-design.md`, "Components").
//! A notice (`div.box`, `.note` or `.alert`) is a state the reader must
//! act on or must not miss: an alert, a hold, a refusal. A status line
//! (`p.status`) is a fact about the page's subject that needs no action:
//! what woke the agent, what its next request sends. On a page a notice
//! is the first block under the tabs, then the status line, then the
//! range line and the charts.
//!
//! Both hold a [`Line`]: text, escaped here, with bold, code and links.

use std::fmt::Write as _;

use daffy_core::control::ErrorBody;

use super::inline::Tone;
use super::{Html, id_attr};
use crate::html::escape;

/// The text of a notice or a status line, built from escaped parts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in super::super) struct Line(String);

impl Line {
    pub fn new() -> Self {
        Self::default()
    }

    /// `s`, escaped.
    pub fn text(mut self, s: &str) -> Self {
        self.0.push_str(&escape(s));
        self
    }

    /// `s` in bold: a label (`Woke on`) or a value to see first.
    pub fn bold(mut self, s: &str) -> Self {
        let _ = write!(self.0, "<b>{}</b>", escape(s));
        self
    }

    /// `s` in bold red: the lead of an alert, what was refused or failed.
    pub fn lead(mut self, s: &str) -> Self {
        let _ = write!(self.0, "<b class=\"red\">{}</b>", escape(s));
        self
    }

    /// `s` as code: a field, a file, a command.
    pub fn code(mut self, s: &str) -> Self {
        let _ = write!(self.0, "<code>{}</code>", escape(s));
        self
    }

    /// `inner` as code with the id `id`: a path whose parts are links.
    pub fn code_of(mut self, id: Option<&str>, inner: &Line) -> Self {
        let _ = write!(self.0, "<code{}>{}</code>", id_attr(id), inner.0);
        self
    }

    /// A link to `href` with the text `s`.
    pub fn link(mut self, href: &str, s: &str) -> Self {
        let _ = write!(self.0, "<a href=\"{}\">{}</a>", escape(href), escape(s));
        self
    }

    /// A link with the id `id` (a test or a fragment targets it).
    pub fn link_id(mut self, id: &str, href: &str, s: &str) -> Self {
        let _ =
            write!(self.0, "<a id=\"{}\" href=\"{}\">{}</a>", escape(id), escape(href), escape(s));
        self
    }

    /// A link to `href` with the text `s` in bold: a name to see first.
    pub fn bold_link(mut self, href: &str, s: &str) -> Self {
        let _ = write!(self.0, "<a href=\"{}\"><b>{}</b></a>", escape(href), escape(s));
        self
    }

    /// `s` in bold in `tone`: a status to see first.
    pub fn bold_tone(mut self, s: &str, tone: Tone) -> Self {
        let _ = write!(self.0, "<b class=\"{}\">{}</b>", tone.class(), escape(s));
        self
    }

    /// `inner` in `tone`: a run of links and forms in one color.
    pub fn in_tone(mut self, inner: &Line, tone: Tone) -> Self {
        let _ = write!(self.0, "<span class=\"{}\">{}</span>", tone.class(), inner.0);
        self
    }

    /// This line, then `next`.
    #[must_use]
    pub fn then(mut self, next: &Line) -> Self {
        self.0.push_str(&next.0);
        self
    }

    /// `s` in `tone`: a state word (`up`, `down`), a value about to change.
    pub fn tone(mut self, s: &str, tone: Tone) -> Self {
        let _ = write!(self.0, "<span class=\"{}\">{}</span>", tone.class(), escape(s));
        self
    }

    /// A line break.
    pub fn br(mut self) -> Self {
        self.0.push_str("<br>");
        self
    }

    /// One list item a text, under the line; the list has `id`.
    pub fn list(self, id: Option<&str>, items: impl IntoIterator<Item = String>) -> Self {
        self.items(id, items.into_iter().map(|i| Line::new().text(&i)))
    }

    /// One list item a line (text with code, links and tones), under the
    /// line; the list has `id`.
    pub fn items(mut self, id: Option<&str>, items: impl IntoIterator<Item = Line>) -> Self {
        self.0.push('\n');
        self.0.push_str(super::block::list(id, items).as_str());
        self
    }

    /// `inner` in gray: a fact beside the lead (`Raised 2h ago.`).
    pub fn gray(mut self, inner: &Line) -> Self {
        let _ = write!(self.0, "<span class=\"gray\">{}</span>", inner.0);
        self
    }

    /// `inner` as a small block under the line: a detail of the notice.
    pub fn small(mut self, inner: &Line) -> Self {
        let _ = write!(self.0, "<div class=\"small\">{}</div>", inner.0);
        self
    }

    /// `inner` as a small gray block under the line: why a row is what it is.
    pub fn hint(mut self, inner: &Line) -> Self {
        let _ = write!(self.0, "<div class=\"small gray\">{}</div>", inner.0);
        self
    }

    /// `inner` as the notice's bar of actions: links and forms.
    pub fn bar(mut self, inner: &Line) -> Self {
        let _ = write!(self.0, "<div class=\"bar\">{}</div>", inner.0);
        self
    }

    /// `html`, markup another builder wrote: a link to an event, a log
    /// block, an alert's text, a form.
    pub fn markup(mut self, html: &Html) -> Self {
        self.0.push_str(html.as_str());
        self
    }
}

impl From<Line> for Html {
    /// The line as a value: a cell or a key-value list's value with
    /// links, code and tones in it.
    fn from(line: Line) -> Self {
        Self(line.0)
    }
}

/// The look of a plain line of text that is neither a notice nor a status
/// line: a lead under a heading, a hint under a block, a warning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Look {
    /// Body text.
    Plain,
    /// A fact beside the point (a sort order, an empty part): gray.
    Gray,
    /// A hint under a block (what a button does, where a list comes
    /// from): small and gray.
    Hint,
    /// A small line: a link to more under a block.
    Small,
    /// A warning under a block (truncated, over a limit): small and amber.
    Warn,
}

impl Look {
    fn class(self) -> &'static str {
        match self {
            Self::Plain => "",
            Self::Gray => "gray",
            Self::Hint => "small gray",
            Self::Small => "small",
            Self::Warn => "small amb",
        }
    }

    fn attr(self) -> String {
        match self.class() {
            "" => String::new(),
            c => format!(" class=\"{c}\""),
        }
    }
}

/// A paragraph of `line` in `look`, with the id `id` a live patch or a
/// link targets.
pub(in super::super) fn para(id: Option<&str>, look: Look, line: &Line) -> Html {
    Html(format!("<p{}{}>{}</p>\n", id_attr(id), look.attr(), line.0))
}

/// `line` in `look` inside a line of other text (`span`): a hint
/// beside a button.
pub(in super::super) fn phrase(id: Option<&str>, look: Look, line: &Line) -> Html {
    Html(format!("<span{}{}>{}</span>", id_attr(id), look.attr(), line.0))
}

/// A notice of a state the reader must not miss but need not act on
/// (`div.box.note`).
pub(in super::super) fn note(id: Option<&str>, line: &Line) -> Html {
    Html(format!("<div{} class=\"box note\">{}</div>\n", id_attr(id), line.0))
}

/// A notice of a state the reader must act on: an alert, a hold, a
/// refusal (`div.box.alert`, `role="alert"`).
pub(in super::super) fn alert(id: Option<&str>, line: &Line) -> Html {
    Html(format!("<div{} class=\"box alert\" role=\"alert\">{}</div>\n", id_attr(id), line.0))
}

/// A refusal or a failed read as an alert: what failed in red, its code,
/// and what to do.
pub(in super::super) fn error(e: &ErrorBody) -> Html {
    refusal(None, e)
}

/// [`error`] with an id: the first line of the error in red with its
/// code, its other lines (the fields a check named) a list item each, then
/// the hint.
pub(in super::super) fn refusal(id: Option<&str>, e: &ErrorBody) -> Html {
    let (first, rest) = e.error.split_once('\n').unwrap_or((&e.error, ""));
    let mut line = Line::new().lead(first).text(&format!(" ({})", e.code));
    let fields: Vec<String> =
        rest.lines().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect();
    if !fields.is_empty() {
        line = line.list(None, fields);
    }
    if let Some(h) = &e.hint {
        line = if rest.is_empty() { line.br() } else { line }.text(h);
    }
    alert(id, &line)
}

/// A status line (`p.status`): plain text, no box and no color.
pub(in super::super) fn status(id: Option<&str>, line: &Line) -> Html {
    Html(format!("<p{} class=\"status\">{}</p>\n", id_attr(id), line.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_escapes_every_part() {
        let line = Line::new()
            .bold("Woke on")
            .text(" item <1>, ")
            .code("a&b")
            .text(" at ")
            .link("/agents/pm/events/4?x=\"", "4")
            .br()
            .lead("no <go>");
        assert_eq!(
            line.0,
            "<b>Woke on</b> item &lt;1&gt;, <code>a&amp;b</code> at \
             <a href=\"/agents/pm/events/4?x=&quot;\">4</a><br><b class=\"red\">no &lt;go&gt;</b>"
        );
    }

    #[test]
    fn a_notice_is_a_box_and_a_status_line_is_a_plain_paragraph() {
        let line = Line::new().text("hi");
        assert_eq!(note(Some("n"), &line).as_str(), "<div id=\"n\" class=\"box note\">hi</div>\n");
        assert_eq!(
            alert(None, &line).as_str(),
            "<div class=\"box alert\" role=\"alert\">hi</div>\n"
        );
        assert_eq!(
            status(Some("woke"), &line).as_str(),
            "<p id=\"woke\" class=\"status\">hi</p>\n"
        );
    }

    #[test]
    fn an_error_is_an_alert_with_its_code_and_hint() {
        let e =
            ErrorBody::new("conflict", "the kill switch is <on>", Some("Turn it off.".to_owned()));
        assert_eq!(
            error(&e).as_str(),
            "<div class=\"box alert\" role=\"alert\"><b class=\"red\">the kill switch is &lt;on&gt;</b> \
             (conflict)<br>Turn it off.</div>\n"
        );
        let e = ErrorBody::new("gone", "x", None);
        assert!(!error(&e).as_str().contains("<br>"));
    }

    #[test]
    fn a_refusal_lists_the_lines_after_its_first_then_the_hint() {
        let e =
            ErrorBody::new("invalid", "not valid:\nmodel: <x>\ntools: y", Some("Fix it.".into()));
        assert_eq!(
            refusal(Some("refusal"), &e).as_str(),
            "<div id=\"refusal\" class=\"box alert\" role=\"alert\"><b class=\"red\">not valid:</b> \
             (invalid)\n<ul>\n<li>model: &lt;x&gt;</li>\n<li>tools: y</li>\n</ul>\nFix it.</div>\n"
        );
    }

    #[test]
    fn gray_small_and_bar_wrap_a_line_and_markup_is_kept_as_it_is() {
        let line = Line::new()
            .gray(&Line::new().text("a<"))
            .small(&Line::new().text("b"))
            .bar(&Line::new().markup(&Html::text("<form>")));
        assert_eq!(
            line.0,
            "<span class=\"gray\">a&lt;</span><div class=\"small\">b</div><div class=\"bar\">&lt;form&gt;</div>"
        );
    }

    #[test]
    fn a_paragraph_and_a_phrase_take_their_look_and_id() {
        let line = Line::new().text("a<").tone("up", Tone::Green).bold_link("/x", "pm");
        assert_eq!(
            para(Some("w"), Look::Hint, &line).as_str(),
            "<p id=\"w\" class=\"small gray\">a&lt;<span class=\"grn\">up</span>\
             <a href=\"/x\"><b>pm</b></a></p>\n"
        );
        assert_eq!(para(None, Look::Plain, &Line::new().text("b")).as_str(), "<p>b</p>\n");
        assert_eq!(
            phrase(None, Look::Warn, &Line::new().text("c")).as_str(),
            "<span class=\"small amb\">c</span>"
        );
        assert_eq!(Html::from(Line::new().code("d")).as_str(), "<code>d</code>");
    }

    #[test]
    fn a_list_of_lines_keeps_each_lines_markup() {
        let line = Line::new().items(None, [Line::new().text("a <b> ").code("c")]);
        assert_eq!(line.0, "\n<ul>\n<li>a &lt;b&gt; <code>c</code></li>\n</ul>\n");
    }

    #[test]
    fn a_list_is_one_escaped_item_a_text() {
        let line = Line::new().lead("1 of 2 refused.").list(Some("r"), ["a: <no>".to_owned()]);
        assert_eq!(
            line.0,
            "<b class=\"red\">1 of 2 refused.</b>\n<ul id=\"r\">\n<li>a: &lt;no&gt;</li>\n</ul>\n"
        );
    }
}
