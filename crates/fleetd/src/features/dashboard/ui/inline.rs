//! Inline values, in a cell or beside other text: a link, a value with
//! its whole in `title`, a word in a tone. Each escapes its text.

use super::Html;
use crate::html::escape;

/// The color of a word (`fleetd/dashboard-design.md`, "Class
/// vocabulary": `gray`, `amb`, `red`, `grn`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Tone {
    /// Done, absent, not the point: gray.
    Gray,
    /// Waiting, near a limit: amber.
    Amber,
    /// Failed: red.
    Red,
    /// Done well, granted: green.
    Green,
    /// Working, in progress: blue.
    Blue,
    /// Failed and needs the operator, a count of alerts: bold red.
    RedBold,
}

impl Tone {
    /// The class of a word in this tone.
    pub fn class(self) -> &'static str {
        match self {
            Self::Gray => "gray",
            Self::Amber => "amb",
            Self::Red => "red",
            Self::Green => "grn",
            Self::Blue => "blu",
            Self::RedBold => "redb",
        }
    }
}

/// A link to `href` with the text `text`.
pub(in super::super) fn link(href: &str, text: &str) -> Html {
    Html(format!("<a href=\"{}\">{}</a>", escape(href), escape(text)))
}

/// `text` with `title` (the whole value, the full time) on hover.
pub(in super::super) fn titled(text: &str, title: &str) -> Html {
    Html(format!("<span title=\"{}\">{}</span>", escape(title), escape(text)))
}

/// `summary`, which opens to `body` (`details`): a row of a table that
/// opens to its whole (a catalog tool's description and input schema).
/// The line breaks between the body's blocks are dropped: in a cell that
/// keeps line breaks (prose, code) each would be an empty line. (Text has
/// its `<` and `>` escaped, so only markup has `>\n<`.)
pub(in super::super) fn opens(summary: &Html, body: &Html) -> Html {
    let body = body.as_str().replace(">\n<", "><");
    Html(format!("<details><summary>{summary}</summary>{}</details>", body.trim_end()))
}

/// `text` in gray on a line of its own, only on a phone: what a column
/// hidden there (`Table::wide_col`) would say.
pub(in super::super) fn on_phone(text: &str) -> Html {
    Html(format!("<span class=\"narrow gray\">{}</span>", escape(text)))
}

/// `text` in `tone`.
pub(in super::super) fn tone(text: &str, tone: Tone) -> Html {
    Html(format!("<span class=\"{}\">{}</span>", tone.class(), escape(text)))
}

/// `text` in `tone` with the id `id` a test or a live patch finds.
pub(in super::super) fn tone_id(id: &str, text: &str, tone: Tone) -> Html {
    Html(format!("<span class=\"{}\" id=\"{}\">{}</span>", tone.class(), escape(id), escape(text)))
}

/// `text` in `tone` with `title` (what the value counts) on hover.
pub(in super::super) fn tone_titled(text: &str, tone: Tone, title: &str) -> Html {
    Html(format!(
        "<span class=\"{}\" title=\"{}\">{}</span>",
        tone.class(),
        escape(title),
        escape(text)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_that_opens_keeps_no_line_break_between_its_blocks() {
        let body = Html("<div>a\nb</div>\n<pre>x &gt;\n&lt; y</pre>\n".into());
        assert_eq!(
            opens(&Html::text("t"), &body).as_str(),
            "<details><summary>t</summary><div>a\nb</div><pre>x &gt;\n&lt; y</pre></details>"
        );
    }

    #[test]
    fn inline_values_escape_their_text_and_attributes() {
        assert_eq!(link("/a?b=1&c=2", "<x>").as_str(), "<a href=\"/a?b=1&amp;c=2\">&lt;x&gt;</a>");
        assert_eq!(titled("17:41", "a\"b").as_str(), "<span title=\"a&quot;b\">17:41</span>");
        assert_eq!(
            tone("not sent: <x>", Tone::Red).as_str(),
            "<span class=\"red\">not sent: &lt;x&gt;</span>"
        );
        assert_eq!(tone("pending", Tone::Amber).as_str(), "<span class=\"amb\">pending</span>");
        assert_eq!(tone("dropped", Tone::Gray).as_str(), "<span class=\"gray\">dropped</span>");
        assert_eq!(tone("ok", Tone::Green).as_str(), "<span class=\"grn\">ok</span>");
        assert_eq!(tone("granted", Tone::Green).as_str(), "<span class=\"grn\">granted</span>");
        assert_eq!(tone("3", Tone::RedBold).as_str(), "<span class=\"redb\">3</span>");
        assert_eq!(
            tone_titled("2", Tone::RedBold, "a&b").as_str(),
            "<span class=\"redb\" title=\"a&amp;b\">2</span>"
        );
        assert_eq!(on_phone("a<b").as_str(), "<span class=\"narrow gray\">a&lt;b</span>");
        assert_eq!(
            Html::text("a").then(&tone("b", Tone::Gray)).as_str(),
            "a<span class=\"gray\">b</span>"
        );
    }
}
