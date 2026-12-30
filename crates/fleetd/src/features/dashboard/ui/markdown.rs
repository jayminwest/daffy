//! Safe server-side Markdown for chat message bodies (`fleetd/chat.md`,
//! "`/chat/*` pages"): paragraphs, headings, lists, fenced and inline code,
//! emphasis and links. Every text goes through [`escape`]; a link's `href`
//! is `http:`, `https:` or `mailto:` and anything else renders as its own
//! text. A message body is never raw HTML.

use std::fmt::Write as _;

use super::Html;
use crate::html::escape;

/// `source` as HTML: escaped, unclamped, with no raw HTML.
pub(super) fn render(source: &str) -> Html {
    let lines: Vec<&str> = source.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    Html(blocks(&lines))
}

/// The block markup of `lines`.
fn blocks(lines: &[&str]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let t = line.trim();
        if t.is_empty() {
            i += 1;
        } else if let Some(marker) = fence(t) {
            i = code_block(lines, i, marker, &mut out);
        } else if let Some((level, text)) = heading(line) {
            let _ = writeln!(out, "<h{level}>{}</h{level}>", inline(text));
            i += 1;
        } else if let Some((ordered, _)) = list_item(line) {
            i = list(lines, i, ordered, &mut out);
        } else {
            i = paragraph(lines, i, &mut out);
        }
    }
    out
}

/// The fence marker of a line that opens or closes a code block.
fn fence(t: &str) -> Option<&'static str> {
    if t.starts_with("```") {
        Some("```")
    } else if t.starts_with("~~~") {
        Some("~~~")
    } else {
        None
    }
}

/// The fenced code block at `i`, written escaped, and the line after it.
fn code_block(lines: &[&str], i: usize, marker: &str, out: &mut String) -> usize {
    let mut code = String::new();
    let mut j = i + 1;
    while j < lines.len() && !lines[j].trim_start().starts_with(marker) {
        code.push_str(lines[j]);
        code.push('\n');
        j += 1;
    }
    let _ = writeln!(out, "<pre class=\"code\"><code>{}</code></pre>", escape(&code));
    if j < lines.len() { j + 1 } else { j }
}

/// `line` as a heading: its level (1 to 6) and its text.
fn heading(line: &str) -> Option<(usize, &str)> {
    let t = line.trim_start();
    let level = t.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = t[level..].strip_prefix(' ')?;
    Some((level, rest.trim_end()))
}

/// `line` as a list item: whether the list is ordered, and the item's text.
fn list_item(line: &str) -> Option<(bool, &str)> {
    let t = line.trim_start();
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = t.strip_prefix(marker) {
            return Some((false, rest));
        }
    }
    let digits = t.bytes().take_while(|b| b.is_ascii_digit()).count();
    let rest = t.get(digits..)?.strip_prefix(". ")?;
    (digits > 0).then_some((true, rest))
}

/// The list at `i`, written as `<ul>` or `<ol>`, and the line after it.
fn list(lines: &[&str], i: usize, ordered: bool, out: &mut String) -> usize {
    let tag = if ordered { "ol" } else { "ul" };
    let _ = writeln!(out, "<{tag}>");
    let mut j = i;
    while j < lines.len() {
        let Some((here, text)) = list_item(lines[j]) else { break };
        if here != ordered {
            break;
        }
        let _ = writeln!(out, "<li>{}</li>", inline(text.trim_end()));
        j += 1;
    }
    let _ = writeln!(out, "</{tag}>");
    j
}

/// Whether `line` starts a block of its own (not a paragraph's next line).
fn starts_block(line: &str) -> bool {
    let t = line.trim();
    fence(t).is_some() || heading(line).is_some() || list_item(line).is_some()
}

/// The paragraph at `i`: its lines joined with breaks, and the line after.
fn paragraph(lines: &[&str], i: usize, out: &mut String) -> usize {
    let mut j = i;
    let mut parts = Vec::new();
    while j < lines.len() {
        let line = lines[j];
        if line.trim().is_empty() || (j > i && starts_block(line)) {
            break;
        }
        parts.push(inline(line.trim_end()));
        j += 1;
    }
    let _ = writeln!(out, "<p>{}</p>", parts.join("<br>\n"));
    j
}

/// `text` with inline code, links and emphasis, every text escaped.
fn inline(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if c == '`' {
            if let Some(end) = rest[1..].find('`') {
                let _ = write!(out, "<code>{}</code>", escape(&rest[1..1 + end]));
                rest = &rest[2 + end..];
                continue;
            }
        } else if c == '[' {
            if let Some((label, url, used)) = link(rest) {
                if allowed(url) {
                    let _ = write!(out, "<a href=\"{}\">{}</a>", escape(url), inline(label));
                } else {
                    out.push_str(&escape(&rest[..used]));
                }
                rest = &rest[used..];
                continue;
            }
        } else if c == '*' || c == '_' {
            if let Some((tag, inner, used)) = emphasis(rest, c) {
                let _ = write!(out, "<{tag}>{}</{tag}>", inline(inner));
                rest = &rest[used..];
                continue;
            }
        }
        push_char(&mut out, c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// The link at the start of `rest` (`[label](url)`): its label, URL and
/// bytes used.
fn link(rest: &str) -> Option<(&str, &str, usize)> {
    let close = rest.find("](")?;
    let after = &rest[close + 2..];
    let end = after.find(')')?;
    let label = &rest[1..close];
    let url = after[..end].trim();
    Some((label, url, close + 2 + end + 1))
}

/// Whether `url` may be a link's `href`: `http:`, `https:` or `mailto:`
/// and no white space or control character.
fn allowed(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let scheme =
        lower.starts_with("https:") || lower.starts_with("http:") || lower.starts_with("mailto:");
    scheme && !url.is_empty() && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// The emphasis at the start of `rest`: its tag, inner text and bytes used.
fn emphasis(rest: &str, c: char) -> Option<(&'static str, &str, usize)> {
    if rest[1..].starts_with(c) {
        let end = rest[2..].find(c)?;
        if end == 0 || !rest[2 + end + 1..].starts_with(c) {
            return None;
        }
        return Some(("strong", &rest[2..2 + end], 4 + end));
    }
    let end = rest[1..].find(c)?;
    if end == 0 {
        return None;
    }
    Some(("em", &rest[1..1 + end], 2 + end))
}

/// `c` escaped, appended to `out`.
fn push_char(out: &mut String, c: char) {
    match c {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '"' => out.push_str("&quot;"),
        '\'' => out.push_str("&#39;"),
        _ => out.push(c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_html_and_bad_links_are_text() {
        let html = render("<script>alert(1)</script> [x](javascript:alert(1))").into_string();
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"), "{html}");
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("<a "), "{html}");
        assert!(html.contains("[x](javascript:alert(1))"), "{html}");
        let img = render("<img src=x onerror=alert(1)>").into_string();
        assert!(img.contains("&lt;img src=x onerror=alert(1)&gt;"), "{img}");
        assert!(!img.contains("<img"), "{img}");
    }

    #[test]
    fn allowed_links_are_anchors() {
        for url in ["https://example.com/a?b=1&c=2", "http://x.y", "mailto:op@x.y"] {
            let html = render(&format!("[here]({url})")).into_string();
            assert!(html.contains(&format!("<a href=\"{}\">here</a>", escape(url))), "{html}");
        }
        let bad = render("[x](data:text/html,<script>)").into_string();
        assert!(!bad.contains("<a "), "{bad}");
        let quote = render("[x](https://e.com/\" onmouseover=\"y)").into_string();
        assert!(!quote.contains("\" onmouseover=\""), "{quote}");
    }

    #[test]
    fn blocks_headings_lists_code_and_emphasis() {
        let source = "# Title\n\nOne *two* **three** `four`.\n- a\n- b\n\n1. x\n2. y\n\n```\n\
                      let x = 1 < 2;\n```";
        let html = render(source).into_string();
        for part in [
            "<h1>Title</h1>",
            "<p>One <em>two</em> <strong>three</strong> <code>four</code>.</p>",
            "<ul>\n<li>a</li>\n<li>b</li>\n</ul>",
            "<ol>\n<li>x</li>\n<li>y</li>\n</ol>",
            "<pre class=\"code\"><code>let x = 1 &lt; 2;\n</code></pre>",
        ] {
            assert!(html.contains(part), "{part}\n{html}");
        }
        assert_eq!(render("a\nb").into_string(), "<p>a<br>\nb</p>\n");
    }
}
