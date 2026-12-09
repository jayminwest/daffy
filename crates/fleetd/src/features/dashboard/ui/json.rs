//! The JSON view (`fleetd/dashboard-design.md`, "JSON view"): a JSON
//! value rendered from its parsed form, no script. An object is its keys,
//! one a line, a level indented 2ch; an array its items by index; a scalar
//! on its key's line. A string with a line break or of more than 120
//! characters is a text block (kind code) labeled `text, <size>`; a string
//! that parses as an object or array is that value, nested, labeled `JSON
//! in a string`. A value whose rendering is more than
//! `dashboard.json_collapse` bytes is closed in `details`, its summary
//! what it is and its size. [`raw`] adds the exact text under the view;
//! [`event`] is [`raw`] with the values under the top level open too (an
//! event's payload).

use serde_json::Value as Json;

use super::{Html, Kind, limits, size, text};
use crate::html::escape;

/// The longest string shown on its key's line.
const INLINE_MAX: usize = 120;

/// How many `{` or `[` of a prose text [`split`] tries as the start of
/// its JSON.
const SPLIT_TRIES: usize = 8;

/// What an entry shows after its key.
enum Body {
    /// A scalar, on the key's line.
    Inline(String),
    /// A value under its key: what it is, its markup, its size in bytes.
    Block { what: String, inner: String, bytes: usize },
}

/// `n` things: `1 item`, `15 items`.
fn count(n: usize, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

/// A string that is a JSON object or array, parsed.
fn nested(s: &str) -> Option<Json> {
    let t = s.trim_start();
    if !t.starts_with('{') && !t.starts_with('[') {
        return None;
    }
    serde_json::from_str::<Json>(s).ok().filter(|v| v.is_object() || v.is_array())
}

fn inline(class: &str, text: &str) -> Body {
    Body::Inline(format!("<span class=\"{class}\">{}</span>", escape(text)))
}

/// What `v` shows; `open`: the levels inside it that stay open whatever
/// their size.
fn body(v: &Json, open: usize) -> Body {
    match v {
        Json::Null | Json::Bool(_) => inline("st", &v.to_string()),
        Json::Number(n) => inline("num", &n.to_string()),
        Json::Array(a) if a.is_empty() => inline("code", "[]"),
        Json::Object(o) if o.is_empty() => inline("code", "{}"),
        Json::Array(a) => Body::Block {
            what: format!("array, {}", count(a.len(), "item")),
            inner: list(v, open),
            bytes: v.to_string().len(),
        },
        Json::Object(o) => Body::Block {
            what: format!("object, {}", count(o.len(), "key")),
            inner: list(v, open),
            bytes: v.to_string().len(),
        },
        Json::String(s) => match nested(s) {
            Some(n) => Body::Block {
                what: "JSON in a string".into(),
                inner: list(&n, open),
                bytes: s.len(),
            },
            None if s.contains('\n') || s.chars().count() > INLINE_MAX => Body::Block {
                what: "text".into(),
                inner: text::code_whole(s).into_string(),
                bytes: s.len(),
            },
            None => inline("code", &v.to_string()),
        },
    }
}

/// The entries of an object or array, in a `ul`; `open` as [`item`].
fn list(v: &Json, open: usize) -> String {
    let mut out = String::from("<ul>");
    match v {
        Json::Object(o) => {
            for (k, v) in o {
                let key = format!("<span class=\"id\">{}</span>: ", Kind::Ident.render(k));
                out.push_str(&item(&key, v, open));
            }
        }
        Json::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                out.push_str(&item(&format!("<span class=\"id\">{i}</span>: "), v, open));
            }
        }
        _ => {}
    }
    out.push_str("</ul>");
    out
}

/// One entry: `key` (markup) and its value; closed when it is larger
/// than `dashboard.json_collapse`, but for `open` levels from here down.
fn item(key: &str, v: &Json, open: usize) -> String {
    match body(v, open.saturating_sub(1)) {
        Body::Inline(s) => format!("<li>{key}{s}</li>"),
        Body::Block { what, inner, bytes }
            if open == 0 && bytes > limits::current().json_collapse =>
        {
            shut(key, &what, &inner, bytes)
        }
        Body::Block { what, inner, bytes } => {
            let what = if what == "text" { format!("text, {}", size(bytes)) } else { what };
            format!("<li>{key}<span class=\"gray\">{what}</span>{inner}</li>")
        }
    }
}

/// An entry closed in `details`: `key`, what it is and its size, then
/// `inner` when opened.
fn shut(key: &str, what: &str, inner: &str, bytes: usize) -> String {
    format!(
        "<li><details><summary>{key}<span class=\"gray\">{what}, {}</span></summary>{inner}</details></li>",
        size(bytes)
    )
}

/// The lines `v` takes open: one per entry, a text block its own lines.
fn rows(v: &Json) -> usize {
    match v {
        Json::Array(a) => 1 + a.iter().map(rows).sum::<usize>(),
        Json::Object(o) => 1 + o.values().map(rows).sum::<usize>(),
        Json::String(s) => nested(s).map_or_else(|| 1 + s.lines().count(), |n| 1 + rows(&n)),
        _ => 1,
    }
}

/// The JSON of a prose text: the whole text, or its tail from a `{` or
/// `[` that starts the text or follows a space, when that parses as an
/// object or array; with the lead before it.
pub(super) fn split(text: &str) -> Option<(&str, Json)> {
    text.char_indices()
        .filter(|&(i, c)| {
            (c == '{' || c == '[') && (i == 0 || text[..i].ends_with(char::is_whitespace))
        })
        .take(SPLIT_TRIES)
        .find_map(|(i, _)| nested(&text[i..]).map(|v| (&text[..i], v)))
}

/// `v` as a JSON view inside other text (a prose value of at most
/// `lines` lines): what it is, then its entries; closed past
/// `dashboard.json_collapse` or when it takes more than `lines` lines open.
pub(super) fn closed(v: &Json, lines: usize) -> Html {
    let entry = match body(v, 0) {
        Body::Block { what, inner, bytes } if rows(v) > lines => shut("", &what, &inner, bytes),
        _ => item("", v, 0),
    };
    Html::trusted(format!("<div class=\"json\"><ul>{entry}</ul></div>"))
}

/// `v` as a JSON view (`div.json`); its top level is open.
pub(in super::super) fn view(v: &Json) -> Html {
    view_open(v, 0)
}

/// [`view`] with `open` levels under the top open too.
fn view_open(v: &Json, open: usize) -> Html {
    let inner = match v {
        Json::Object(o) if !o.is_empty() => list(v, open),
        Json::Array(a) if !a.is_empty() => list(v, open),
        _ => format!("<ul>{}</ul>", item("", v, 1)),
    };
    Html::trusted(format!("<div class=\"json\">{inner}</div>\n"))
}

/// `text` as stored: the JSON view of its value, then the exact text in
/// `details.raw` for copying. Text that does not parse is a code block
/// under a notice that says so.
pub(in super::super) fn raw(text: &str) -> Html {
    raw_open(text, 0)
}

/// An event as stored: [`raw`] with the values of its top level open
/// whatever their size (its payload), theirs closed past the limit.
pub(in super::super) fn event(text: &str) -> Html {
    raw_open(text, 1)
}

fn raw_open(text: &str, open: usize) -> Html {
    match serde_json::from_str::<Json>(text) {
        Ok(v) => Html::trusted(format!(
            "{}<details class=\"raw\"><summary>raw JSON ({})</summary>{}</details>\n",
            view_open(&v, open),
            size(text.len()),
            text::code_whole(text)
        )),
        Err(e) => Html::trusted(format!(
            "<div class=\"box note\">Not JSON: {}.</div>\n{}",
            escape(&e.to_string()),
            text::code(text)
        )),
    }
}

/// A text as stored (a request part, a tool's answer): the JSON view and
/// the raw text when it is a JSON object or array, else a code block.
pub(in super::super) fn stored(text: &str) -> Html {
    if nested(text).is_some() { raw(text) } else { text::code(text) }
}

/// [`stored`] closed behind `details` (summary `show`): a text in a table
/// cell that the reader opens (a request part).
pub(in super::super) fn stored_closed(text: &str) -> Html {
    Html::trusted(format!("<details><summary>show</summary>{}</details>", stored(text)))
}

/// A blob (`core/log.md`): [`stored`] of its text.
pub(in super::super) fn blob(bytes: &[u8]) -> Html {
    stored(&String::from_utf8_lossy(bytes))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn scalars_are_on_their_keys_line_and_a_key_is_an_identifier() {
        let v = json!({"n": 1.5, "ok": true, "none": null, "s": "a \"b\" <c>", "e": [], "<k>": {}});
        assert_eq!(
            view(&v).as_str(),
            "<div class=\"json\"><ul>\
             <li><span class=\"id\">&lt;k&gt;</span>: <span class=\"code\">{}</span></li>\
             <li><span class=\"id\">e</span>: <span class=\"code\">[]</span></li>\
             <li><span class=\"id\">n</span>: <span class=\"num\">1.5</span></li>\
             <li><span class=\"id\">none</span>: <span class=\"st\">null</span></li>\
             <li><span class=\"id\">ok</span>: <span class=\"st\">true</span></li>\
             <li><span class=\"id\">s</span>: <span class=\"code\">&quot;a \\&quot;b\\&quot; &lt;c&gt;&quot;</span></li>\
             </ul></div>\n"
        );
        assert_eq!(
            view(&json!(7)).as_str(),
            "<div class=\"json\"><ul><li><span class=\"num\">7</span></li></ul></div>\n"
        );
    }

    #[test]
    fn nested_values_are_indented_lists_and_an_array_shows_its_indexes() {
        let v = json!({"a": [1, {"b": "x"}]});
        assert_eq!(
            view(&v).as_str(),
            "<div class=\"json\"><ul><li><span class=\"id\">a</span>: <span class=\"gray\">array, 2 items</span>\
             <ul><li><span class=\"id\">0</span>: <span class=\"num\">1</span></li>\
             <li><span class=\"id\">1</span>: <span class=\"gray\">object, 1 key</span><ul>\
             <li><span class=\"id\">b</span>: <span class=\"code\">&quot;x&quot;</span></li></ul></li></ul></li></ul></div>\n"
        );
    }

    #[test]
    fn a_long_string_is_a_text_block_and_a_json_string_is_nested_both_closed_past_the_limit() {
        let text = (0..300).map(|i| format!("line {i}\n")).collect::<Vec<_>>().concat();
        let items: Vec<_> = (0..15)
            .map(|i| json!({"id": i, "name": format!("item {i}"), "pad": "p".repeat(40)}))
            .collect();
        let inner = serde_json::to_string(&items).unwrap();
        let v = json!({"text": text, "list": inner, "short": "two\nlines"});
        let html = view(&v).into_string();
        let text_block = format!(
            "<li><details><summary><span class=\"id\">text</span>: <span class=\"gray\">text, {}</span></summary>\
             <pre class=\"code\">line 0\nline 1\n",
            size(text.len())
        );
        assert!(html.contains(&text_block), "{html}");
        let nested = format!(
            "<li><details><summary><span class=\"id\">list</span>: <span class=\"gray\">JSON in a string, {}</span>\
             </summary><ul><li><span class=\"id\">0</span>: ",
            size(inner.len())
        );
        assert!(html.contains(&nested), "{html}");
        assert!(html.contains(
            "<span class=\"id\">name</span>: <span class=\"code\">&quot;item 14&quot;</span>"
        ));
        assert!(
            html.contains(
                "<li><span class=\"id\">short</span>: <span class=\"gray\">text, 9 B</span>\
             <pre class=\"code\">two\nlines</pre>\n</li>"
            ),
            "{html}"
        );
    }

    #[test]
    fn raw_text_follows_the_view_and_text_that_does_not_parse_is_code_under_a_notice() {
        let text = "{\n  \"a\": 1\n}";
        let html = raw(text).into_string();
        assert!(
            html.starts_with("<div class=\"json\"><ul><li><span class=\"id\">a</span>"),
            "{html}"
        );
        let tail = format!(
            "<details class=\"raw\"><summary>raw JSON ({})</summary><pre class=\"code\">{}</pre>\n</details>\n",
            size(text.len()),
            escape(text)
        );
        assert!(html.ends_with(&tail), "{html}");
        let html = raw("{oops").into_string();
        assert!(html.starts_with("<div class=\"box note\">Not JSON: "), "{html}");
        assert!(html.ends_with("<pre class=\"code\">{oops</pre>\n"), "{html}");
    }

    #[test]
    fn json_in_a_prose_text_is_split_from_its_lead_and_closed_past_the_limit() {
        let body: Vec<_> =
            (0..20).map(|i| json!({"attempt": i, "message": "m".repeat(80)})).collect();
        let body = serde_json::to_string(&body).unwrap();
        let text = format!("upstream answered 529. Body: {body}");
        let (lead, v) = split(&text).unwrap();
        assert_eq!(lead, "upstream answered 529. Body: ");
        assert_eq!(v.as_array().unwrap().len(), 20);
        let html = closed(&v, 12).into_string();
        let summary = format!(
            "<div class=\"json\"><ul><li><details><summary><span class=\"gray\">array, 20 items, {}</span></summary>",
            size(body.len())
        );
        assert!(html.starts_with(&summary), "{html}");
        // A small value is open; a brace inside a word or text that is not
        // JSON is prose.
        assert!(!closed(&json!({"a": 1}), 12).as_str().contains("<details>"));
        // Under the limit but longer than the value's lines (a table
        // cell's): closed too, with what it is and its size.
        let lanes = json!([{"id": 1, "status": "merged"}, {"id": 2, "status": "open"}]);
        assert!(!closed(&lanes, 12).as_str().contains("<details>"));
        let cell = closed(&lanes, 4).into_string();
        assert!(
            cell.starts_with(
                "<div class=\"json\"><ul><li><details><summary><span class=\"gray\">array, 2 items, 53 B</span>"
            ),
            "{cell}"
        );
        assert_eq!(split("{\"a\": [1]}").unwrap().0, "");
        assert!(split("a{\"b\": 1}").is_none());
        assert!(split("see [the list] and {x}").is_none());
    }

    #[test]
    fn an_events_payload_is_open_and_its_large_values_closed() {
        let rows: Vec<_> = (0..40).map(|i| json!({"id": i, "pad": "p".repeat(40)})).collect();
        let text = json!({"seq": 5, "payload": {"rows": rows, "n": 1}}).to_string();
        let html = event(&text).into_string();
        assert!(html.contains("<li><span class=\"id\">payload</span>: <span class=\"gray\">object, 2 keys</span><ul>"), "{html}");
        assert!(html.contains("<li><details><summary><span class=\"id\">rows</span>: "), "{html}");
        // As stored elsewhere, the payload is closed.
        let html = raw(&text).into_string();
        assert!(
            html.contains("<li><details><summary><span class=\"id\">payload</span>: "),
            "{html}"
        );
    }

    #[test]
    fn a_blob_on_one_line_is_a_json_view_and_any_other_blob_a_code_block() {
        let big: Vec<_> = (0..200).map(|i| json!({"k": i, "v": "x".repeat(70)})).collect();
        let bytes = serde_json::to_vec(&big).unwrap();
        assert!(bytes.len() > 16_000);
        let html = blob(&bytes).into_string();
        assert!(
            html.starts_with("<div class=\"json\"><ul><li><span class=\"id\">0</span>"),
            "{html}"
        );
        assert!(html.contains("<details class=\"raw\">"));
        assert_eq!(blob(b"not <json>").as_str(), "<pre class=\"code\">not &lt;json&gt;</pre>\n");
    }
}
