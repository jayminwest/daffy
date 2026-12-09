//! Long text (`fleetd/dashboard-design.md`, "Clamp" and the prose and
//! code blocks): [`clamp`] shows a prose value's first
//! `dashboard.clamp_lines` lines (a code value's four times as many) and
//! the whole behind `details.more`; a clamp hides, it never truncates.
//! [`prose_value`] is a prose value: clamped, and the JSON in it a JSON
//! view ("Content kinds": a value that is JSON is structured wherever it
//! appears). [`prose`] and [`code`] are the blocks of one text outside a
//! table.

use std::fmt::Write as _;

use super::{Html, Kind, json, limits, size};
use crate::html::escape;

/// The lines, and the bytes, a value of `kind` shows before `show all`.
fn limits(kind: Kind) -> (usize, usize) {
    let clamp = limits::current().clamp_lines;
    let lines = match kind {
        Kind::Code => clamp * 4,
        _ => clamp,
    };
    (lines, lines * 100)
}

/// The part of `text` a clamp shows: its first `lines` lines and at most
/// `bytes` bytes, cut at a line break or a word. `None` when the whole
/// fits.
fn cut(text: &str, lines: usize, bytes: usize) -> Option<&str> {
    let over_lines = text.lines().count() > lines;
    if !over_lines && text.len() <= bytes {
        return None;
    }
    let mut end =
        text.match_indices('\n').nth(lines.saturating_sub(1)).map_or(text.len(), |(i, _)| i);
    if end > bytes {
        end = (0..=bytes).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
        if let Some(space) = text[..end].rfind(char::is_whitespace).filter(|&i| i > 0) {
            end = space;
        }
    }
    Some(text[..end].trim_end())
}

/// `text` as a value of `kind` (prose or code), escaped: whole when it
/// fits, else its first lines and then `details.more` with the whole,
/// its summary `show all (4.1 KB)`. Inside a `pre` or a cell that keeps
/// line breaks, so it adds none of its own.
pub(in super::super) fn clamp(text: &str, kind: Kind) -> Html {
    let (lines, bytes) = limits(kind);
    clamp_at(text, lines, bytes)
}

/// [`clamp`] past `lines` lines or `lines` × 100 bytes, whatever the kind:
/// a code value in a key-value list.
pub(in super::super) fn clamp_lines(text: &str, lines: usize) -> Html {
    clamp_at(text, lines, lines * 100)
}

/// [`clamp`] past `lines` lines or `bytes` bytes.
fn clamp_at(text: &str, lines: usize, bytes: usize) -> Html {
    match cut(text, lines, bytes) {
        None => Html::text(text),
        Some(head) => Html::trusted(format!(
            "{}<details class=\"more\"><summary>show all ({})</summary>{}</details>",
            escape(head),
            size(text.len()),
            escape(text)
        )),
    }
}

/// A prose value (a message, an alert text) clamped past `lines` lines
/// (`dashboard.clamp_lines`, or a third of it in a data table) or 100
/// bytes a line. A JSON object or array in it, the whole text or its tail
/// after a lead (`Body: [...]`), is a JSON view under the lead, closed
/// past `dashboard.json_collapse` or when it takes more than
/// `dashboard.clamp_lines` lines open (in a table cell too: a small
/// object stays open).
pub(in super::super) fn prose_value(text: &str, lines: usize) -> Html {
    let clamp = |s: &str| clamp_lines(s, lines);
    match json::split(text) {
        Some((lead, v)) => {
            let lead = lead.trim_end();
            let lead = if lead.is_empty() { Html::default() } else { clamp(lead) };
            lead.then(&json::closed(&v, limits::current().clamp_lines))
        }
        None => clamp(text),
    }
}

/// `html` with each `http://` or `https://` URL of its text (outside
/// its tags and links) a link: an alert's text, where a URL is the next
/// thing the operator opens. A URL ends at white space, a quote, `<` or
/// an escaped one (`&quot;`, `&lt;`, `&gt;`, `&#39;`), and its last
/// `.`, `,`, `;`, `:`, `!`, `?` or `)` stays text. `html` is escaped
/// already, so the URL is its own `href`.
pub(in super::super) fn linked(html: &Html) -> Html {
    let s = html.as_str();
    let mut out = String::with_capacity(s.len());
    let (mut i, mut in_tag, mut in_link) = (0, false, false);
    while i < s.len() {
        let rest = &s[i..];
        if in_tag {
            let end = rest.find('>').map_or(rest.len(), |e| e + 1);
            in_link = (in_link || rest.starts_with("<a ")) && !rest.starts_with("</a>");
            out.push_str(&rest[..end]);
            (i, in_tag) = (i + end, false);
        } else if rest.starts_with('<') {
            in_tag = true;
        } else if !in_link && (rest.starts_with("http://") || rest.starts_with("https://")) {
            let url = url_at(rest);
            let _ = write!(out, "<a href=\"{url}\">{url}</a>");
            i += url.len();
        } else {
            let c = rest.chars().next().unwrap_or_default();
            out.push(c);
            i += c.len_utf8();
        }
    }
    Html::trusted(out)
}

/// The URL at the start of `s` (escaped text): up to its end
/// ([`linked`]), less its trailing punctuation.
fn url_at(s: &str) -> &str {
    let mut end = s.len();
    for (at, c) in s.char_indices() {
        let entity = ["&quot;", "&lt;", "&gt;", "&#39;"].iter().any(|e| s[at..].starts_with(e));
        if c.is_whitespace() || matches!(c, '<' | '"' | '\'') || entity {
            end = at;
            break;
        }
    }
    s[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')'])
}

/// One prose text outside a table (`div.prose`): its line breaks kept,
/// at most `--measure` wide, clamped.
pub(in super::super) fn prose(text: &str) -> Html {
    Html::trusted(format!(
        "<div class=\"prose\">{}</div>\n",
        prose_value(text, limits::current().clamp_lines)
    ))
}

/// One code text (`pre.code`): wrapped, never scrolled sideways; past
/// four times `dashboard.clamp_lines` lines its first lines, the whole in
/// a `pre.code` behind `details.more`.
pub(in super::super) fn code(text: &str) -> Html {
    let (lines, bytes) = limits(Kind::Code);
    code_at(text, lines, bytes)
}

/// [`code`] clamped as a prose value is, past `dashboard.clamp_lines`
/// lines: a preview of a text that has a place of its own (`state.md`,
/// a file of the files page; the last envelope, its event).
pub(in super::super) fn code_preview(text: &str) -> Html {
    let (lines, bytes) = limits(Kind::Prose);
    code_at(text, lines, bytes)
}

/// [`code`] past `lines` lines or `bytes` bytes.
fn code_at(text: &str, lines: usize, bytes: usize) -> Html {
    match cut(text, lines, bytes) {
        None => code_whole(text),
        Some(head) => Html::trusted(format!(
            "<pre class=\"code\">{}</pre>\n<details class=\"more\"><summary>show all ({})</summary>\
             <pre class=\"code\">{}</pre></details>\n",
            escape(head),
            size(text.len()),
            escape(text)
        )),
    }
}

/// One code text, never clamped: a file on its own page.
pub(in super::super) fn code_whole(text: &str) -> Html {
    Html::trusted(format!("<pre class=\"code\">{}</pre>\n", escape(text)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::dashboard::ui::limits::Limits;

    fn lines(n: usize) -> String {
        (1..=n).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn a_short_value_is_whole_and_escaped() {
        assert_eq!(clamp("a <b>\nc", Kind::Prose).as_str(), "a &lt;b&gt;\nc");
        assert_eq!(clamp("", Kind::Code).as_str(), "");
        assert_eq!(clamp(&lines(12), Kind::Prose).as_str(), lines(12));
    }

    #[test]
    fn a_prose_value_past_the_clamp_shows_its_first_lines_and_the_whole_behind_details() {
        let text = lines(13);
        let html = clamp(&text, Kind::Prose).into_string();
        let (head, rest) = html.split_once("<details").unwrap();
        assert_eq!(head, lines(12));
        assert_eq!(
            rest,
            format!(
                " class=\"more\"><summary>show all ({} B)</summary>{text}</details>",
                text.len()
            )
        );
        // A code value keeps four times the lines.
        assert_eq!(clamp(&text, Kind::Code).as_str(), text);
    }

    #[test]
    fn a_long_line_is_cut_at_a_word_and_a_4_kb_message_says_its_size() {
        let text = "word ".repeat(820);
        let html = clamp(&text, Kind::Prose).into_string();
        let (head, rest) = html.split_once("<details").unwrap();
        assert!(head.len() <= 1200 && head.ends_with("word"), "{head}");
        assert!(rest.starts_with(" class=\"more\"><summary>show all (4.0 KB)</summary>"), "{rest}");
        assert!(rest.contains(&text), "nothing is left out");
        // No word or character is split, even with no space to cut at.
        let wide = "é".repeat(700);
        let head = cut(&wide, 12, 1200).unwrap();
        assert_eq!(head.len(), 1200);
    }

    #[test]
    fn a_url_in_the_text_is_a_link_and_markup_and_links_stay_as_they_are() {
        let html =
            Kind::Prose.render("see https://ci.example.com/run?a=1&b=<2>. Or http://x.io/p),");
        assert_eq!(
            linked(&html).as_str(),
            "see <a href=\"https://ci.example.com/run?a=1&amp;b=\">https://ci.example.com/run?a=1&amp;b=</a>\
             &lt;2&gt;. Or <a href=\"http://x.io/p\">http://x.io/p</a>),"
        );
        let markup = Html::trusted(
            "<a href=\"https://a.io\">https://a.io</a> <span title=\"https://b.io\">x</span>",
        );
        assert_eq!(linked(&markup), markup, "no link in a link or a tag");
        assert_eq!(linked(&Html::text("no url: http:/x")).as_str(), "no url: http:/x");
    }

    #[test]
    fn a_prose_value_keeps_its_line_breaks_and_shows_its_json_as_a_json_view() {
        assert_eq!(prose_value("**1. Retire**\n- a\n- b", 12).as_str(), "**1. Retire**\n- a\n- b");
        let html = prose_value("answered 529. Body: {\"error\": \"<x>\"}", 12).into_string();
        assert!(html.starts_with("answered 529. Body:<div class=\"json\"><ul><li>"), "{html}");
        assert!(html.contains("&quot;&lt;x&gt;&quot;"), "{html}");
        assert!(prose_value("[1, 2]", 12).as_str().starts_with("<div class=\"json\">"));
        // A procedure's result of more entries than clamp_lines is closed,
        // a small one open, in a cell too.
        let tall = format!("run 7 succeeded.\nResult: {:?}", (0..12).collect::<Vec<_>>());
        assert!(prose_value(&tall, 4).as_str().contains("<li><details><summary>"), "{tall}");
        assert!(!prose_value("Result: [1, 2, 3, 4, 5]", 4).as_str().contains("<details>"));
        // Kind::Prose renders the same way; in a table cell it shows a third
        // of the lines.
        assert_eq!(
            Kind::Prose.render("[1, 2]"),
            prose_value("[1, 2]", Limits::default().clamp_lines)
        );
        let text = lines(13);
        let cell = Kind::Prose.cell(&text).into_string();
        assert!(
            cell.starts_with(&format!(
                "{}<details class=\"more\">",
                lines(Limits::default().cell_lines())
            )),
            "{cell}"
        );
    }

    #[test]
    fn blocks_are_a_prose_div_and_a_code_pre_clamped_past_four_times_the_lines() {
        assert_eq!(prose("hi\nthere").as_str(), "<div class=\"prose\">hi\nthere</div>\n");
        assert_eq!(code("a<b").as_str(), "<pre class=\"code\">a&lt;b</pre>\n");
        let text = lines(49);
        let html = code(&text).into_string();
        assert!(
            html.starts_with(&format!(
                "<pre class=\"code\">{}</pre>\n<details class=\"more\">",
                lines(48)
            )),
            "{html}"
        );
        assert!(html.ends_with(&format!("<pre class=\"code\">{text}</pre></details>\n")), "{html}");
        assert_eq!(code_whole(&text).as_str(), format!("<pre class=\"code\">{text}</pre>\n"));
        // A preview keeps a prose value's lines, the whole behind it.
        let html = code_preview(&lines(13)).into_string();
        assert!(
            html.starts_with(&format!(
                "<pre class=\"code\">{}</pre>\n<details class=\"more\">",
                lines(12)
            )),
            "{html}"
        );
        assert!(html.contains(&lines(13)), "nothing is left out");
        assert_eq!(code_preview(&lines(12)), code(&lines(12)));
    }
}
