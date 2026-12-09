//! The blocks a page groups its parts in (`fleetd/dashboard-design.md`,
//! "Layouts", `wide` and `narrow`): a section with the id a live patch
//! or a link targets, and a section heading; each shown everywhere, only
//! wide (hidden on a phone) or only on a phone. And a page's title and a
//! plain list.

use std::fmt::Write as _;

use super::notice::Line;
use super::{Html, id_attr};
use crate::html::escape;

/// Where a block shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Show {
    /// Everywhere.
    All,
    /// Hidden on a phone (`wide`).
    Wide,
    /// Only on a phone (`narrow`).
    Narrow,
}

impl Show {
    fn class(self) -> &'static str {
        match self {
            Self::All => "",
            Self::Wide => "wide",
            Self::Narrow => "narrow",
        }
    }

    fn attr(self) -> String {
        match self.class() {
            "" => String::new(),
            c => format!(" class=\"{c}\""),
        }
    }
}

/// A section (`div`) with the id `id` around `body`, the builders' markup.
pub(in super::super) fn section(id: Option<&str>, show: Show, body: &Html) -> Html {
    Html(format!("<div{}{}>\n{body}</div>\n", id_attr(id), show.attr()))
}

/// A page's title (`h1`) of `line`: the head of a page with no agent
/// head (a list of the fleet, an error, a refused action).
pub(in super::super) fn title(line: &Line) -> Html {
    Html(format!("<h1>{}</h1>\n", Html::from(line.clone())))
}

/// A page's title (`h1`) of plain text `s`.
pub(in super::super) fn h1(s: &str) -> Html {
    title(&Line::new().text(s))
}

/// A list (`ul`) with the id `id`, one item (`li`) a line: names
/// that are links, files in a context.
pub(in super::super) fn list(id: Option<&str>, items: impl IntoIterator<Item = Line>) -> Html {
    let mut out = format!("<ul{}>\n", id_attr(id));
    for i in items {
        let _ = writeln!(out, "<li>{}</li>", Html::from(i));
    }
    out.push_str("</ul>\n");
    Html(out)
}

/// `body` behind `summary` (`details.more`, as a clamp's "show all"):
/// a reference block most readers skip, one line until asked for, so it
/// leaves no void beside a long one. `open` when something in it needs
/// the reader's eye. Nothing is left out of the page.
pub(in super::super) fn folded(summary: &str, open: bool, body: &Html) -> Html {
    let open = if open { " open" } else { "" };
    Html(format!(
        "<details class=\"more\"{open}><summary>{}</summary>\n{body}</details>\n",
        escape(summary)
    ))
}

/// A section heading (`h2`) of plain text `s`, shown everywhere.
pub(in super::super) fn h2(s: &str) -> Html {
    heading(None, Show::All, &Line::new().text(s))
}

/// A section heading (`h2`) with the id `id`.
pub(in super::super) fn heading(id: Option<&str>, show: Show, line: &Line) -> Html {
    Html(format!("<h2{}{}>{}</h2>\n", id_attr(id), show.attr(), Html::from(line.clone())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_section_and_a_heading_say_where_they_show() {
        assert_eq!(
            section(Some("all"), Show::Wide, &Html::text("x\n")).as_str(),
            "<div id=\"all\" class=\"wide\">\nx\n</div>\n"
        );
        assert_eq!(section(None, Show::All, &Html::default()).as_str(), "<div>\n</div>\n");
        assert_eq!(h2("a <b>").as_str(), "<h2>a &lt;b&gt;</h2>\n");
        assert_eq!(
            heading(None, Show::Narrow, &Line::new().text("Need <1>")).as_str(),
            "<h2 class=\"narrow\">Need &lt;1&gt;</h2>\n"
        );
        assert_eq!(
            heading(Some("t"), Show::All, &Line::new().text("a")).as_str(),
            "<h2 id=\"t\">a</h2>\n"
        );
    }

    #[test]
    fn a_folded_block_is_closed_until_asked_for_and_keeps_its_body() {
        let body = Html::text("x\n");
        assert_eq!(
            folded("show <2>", false, &body).as_str(),
            "<details class=\"more\"><summary>show &lt;2&gt;</summary>\nx\n</details>\n"
        );
        assert!(folded("s", true, &body).as_str().starts_with("<details class=\"more\" open>"));
    }

    #[test]
    fn a_title_and_a_list_escape_their_text() {
        assert_eq!(h1("a <b>").as_str(), "<h1>a &lt;b&gt;</h1>\n");
        assert_eq!(title(&Line::new().text("P ").bold("2")).as_str(), "<h1>P <b>2</b></h1>\n");
        let items = [Line::new().link("/a?x=1&y", "a"), Line::new().code("<b>")];
        assert_eq!(
            list(Some("l"), items).as_str(),
            "<ul id=\"l\">\n<li><a href=\"/a?x=1&amp;y\">a</a></li>\n<li><code>&lt;b&gt;</code></li>\n</ul>\n"
        );
        assert_eq!(list(None, []).as_str(), "<ul>\n</ul>\n");
    }
}
