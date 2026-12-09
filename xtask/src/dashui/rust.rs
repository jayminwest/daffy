//! The Rust half of `check:dash-ui`: the string literals that write markup,
//! a class or a `style` attribute, read with `size`'s scanner (production
//! code only: no test file, no inline test block, no comment).

use std::collections::{BTreeMap, BTreeSet};

use super::{DASH, UI, inlets};
use crate::size::{self, sloc};

/// The markup only the `ui` module writes, and the component to use instead.
pub const MARKUP: &[(&str, &str)] = &[
    ("<table", TABLE),
    ("<td", TABLE),
    ("<th", TABLE),
    ("<pre", "ui::text (code block), ui::json (JSON view) or ui::log (log block)"),
    ("<dl", "ui::kv (key-value list)"),
    ("class=\"", CLASS),
    ("class='", CLASS),
    (TRUSTED, HTML_HINT),
    (inlets::HTML, HTML_HINT),
];
const HTML_HINT: &str = "a ui builder: only ui/ makes an Html, from markup it escaped";

/// The elements only the `ui` module writes besides those of [`MARKUP`]:
/// every element a page could put together. Words that are also a
/// placeholder in a hint (`<path>`, `<name>`, `<text>`) are not here.
const ELEMENTS: &[&str] = &[
    "<a",
    "<abbr",
    "<b",
    "<br",
    "<button",
    "<caption",
    "<circle",
    "<code",
    "<datalist",
    "<details",
    "<div",
    "<em",
    "<fieldset",
    "<figcaption",
    "<figure",
    "<footer",
    "<form",
    "<h1",
    "<h2",
    "<h3",
    "<h4",
    "<h5",
    "<h6",
    "<header",
    "<hr",
    "<i",
    "<iframe",
    "<img",
    "<input",
    "<label",
    "<legend",
    "<li",
    "<meter",
    "<nav",
    "<ol",
    "<optgroup",
    "<option",
    "<p",
    "<polyline",
    "<progress",
    "<rect",
    "<script",
    "<section",
    "<select",
    "<small",
    "<span",
    "<strong",
    "<style",
    "<sub",
    "<summary",
    "<sup",
    "<svg",
    "<tbody",
    "<textarea",
    "<tfoot",
    "<thead",
    "<tr",
    "<u",
    "<ul",
];
const ELEMENT_HINT: &str = "a ui builder: block (title, heading, section, list), notice (para, status, Line), inline (link, tone), fields, control";

/// The first element of [`ELEMENTS`] that `text` opens or closes
/// (`<p>`, `<p id=`, `</p>`, `<p{}`), as its pattern.
pub fn element(text: &str) -> Option<&'static str> {
    ELEMENTS.iter().copied().find(|e| {
        let name = &e[1..];
        [format!("<{name}"), format!("</{name}")].iter().any(|open| {
            text.match_indices(open.as_str()).any(|(at, _)| {
                !text[at + open.len()..]
                    .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            })
        })
    })
}

/// What to use instead of markup `pattern` (of [`MARKUP`] or [`ELEMENTS`]).
pub fn hint(pattern: &str) -> &'static str {
    MARKUP.iter().find(|(p, _)| *p == pattern).map_or(ELEMENT_HINT, |(_, h)| h)
}
const TABLE: &str = "ui::table (data table) or ui::kv (key-value list)";
const CLASS: &str = "a ui builder: the component and the value's ui::Kind set the class";
pub const TRUSTED: &str = "Html::trusted(";

/// What the Rust sources hold. `markup` and `trusted`: per file outside
/// `ui/`, each line and its pattern of [`MARKUP`]. `ui` and `pages`: the
/// classes the `ui` module and the pages write, each where it is first.
/// `written`: every name a production literal may write as a class.
#[derive(Debug, Default)]
pub struct Code {
    pub markup: BTreeMap<String, Vec<(usize, &'static str)>>,
    pub trusted: BTreeMap<String, Vec<(usize, &'static str)>>,
    pub style: Vec<String>,
    /// The `ui` functions that take markup as a string (`inlets`).
    pub inlets: Vec<String>,
    pub ui: BTreeMap<String, String>,
    pub pages: BTreeMap<String, String>,
    pub written: BTreeSet<String>,
}

pub fn scan(sources: &[(String, String)]) -> Code {
    let test_only: BTreeSet<String> =
        size::measure(sources).into_iter().filter(|m| m.is_test).map(|m| m.path).collect();
    let mut code = Code::default();
    for (path, src) in sources.iter().filter(|(p, _)| !test_only.contains(p)) {
        let counts = sloc::scan(src);
        let literals: Vec<(usize, String)> = counts
            .literals
            .iter()
            .filter(|l| !l.test)
            .map(|l| (l.line, unescape(&src[l.body.clone()])))
            .collect();
        for (_, text) in &literals {
            code.written.extend(attr_classes(text));
            code.written.extend(class_tokens(text));
        }
        if path.starts_with(DASH) {
            dashboard_file(&mut code, path, src, &counts, &literals);
        }
    }
    code
}

fn dashboard_file(
    code: &mut Code,
    path: &str,
    src: &str,
    counts: &sloc::Counts,
    literals: &[(usize, String)],
) {
    let in_ui = path.starts_with(UI);
    for (line, text) in literals {
        let at = format!("{path}:{line}");
        if text.contains("style=\"") || text.contains("style='") {
            code.style.push(format!(
                "{at}: a style attribute, which the page's Content-Security-Policy blocks; use a component's class"
            ));
        }
        let into = if in_ui { &mut code.ui } else { &mut code.pages };
        for class in attr_classes(text) {
            into.entry(class).or_insert_with(|| at.clone());
        }
        if in_ui {
            continue;
        }
        if let Some(p) =
            MARKUP.iter().map(|(p, _)| *p).find(|p| text.contains(p)).or_else(|| element(text))
        {
            code.markup.entry(path.to_owned()).or_default().push((*line, p));
        }
    }
    let view = code_view(src, counts);
    if in_ui {
        for (class, offset) in class_fn_names(&view, src, counts) {
            code.ui.entry(class).or_insert_with(|| format!("{path}:{}", line_of(src, offset)));
        }
        let texts: Vec<(std::ops::Range<usize>, String)> = counts
            .literals
            .iter()
            .filter(|l| !l.test)
            .map(|l| (l.body.clone(), unescape(&src[l.body.clone()])))
            .collect();
        for i in inlets::string_markup_params(&view, &texts) {
            code.inlets.push(format!(
                "{path}:{}: builder `{}` takes markup as a string (`{}`, {}); take `&Html`, which only the ui builders make, or escape it",
                line_of(src, i.at),
                i.name,
                i.param,
                i.why
            ));
        }
    } else {
        for (offset, p) in inlets::constructions(&view) {
            code.trusted.entry(path.to_owned()).or_default().push((line_of(src, offset), p));
        }
    }
}

/// The text of a literal as written: `\"`, `\'`, `\\` and `\n` read, a
/// line continuation dropped, any other escape kept.
pub fn unescape(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some(e @ ('"' | '\'' | '\\')) => out.push(e),
            Some('n') => out.push('\n'),
            Some('\n') => while chars.next_if(|c| c.is_whitespace()).is_some() {},
            Some(e) => {
                out.push('\\');
                out.push(e);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// A class name as the dashboard writes them: lower case, digits and `-`.
fn is_class(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// `s` without its `{...}` placeholders.
fn without_placeholders(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0usize;
    for c in s.chars() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}

/// The class names of every `class="..."` (or `'...'`) in `text`; a
/// placeholder in it names nothing.
pub fn attr_classes(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for quote in ['"', '\''] {
        let open = format!("class={quote}");
        for (at, _) in text.match_indices(&open) {
            let rest = &text[at + open.len()..];
            let value = rest.split(quote).next().unwrap_or_default();
            let value = without_placeholders(value);
            out.extend(value.split_whitespace().filter(|t| is_class(t)).map(str::to_owned));
        }
    }
    out
}

/// The names of a literal that is nothing but class names (`"bad"`,
/// `" wide"`, `"ln {t}"`): a class a page or a builder may put in an
/// attribute through a placeholder. Any other literal names none.
pub fn class_tokens(text: &str) -> Vec<String> {
    let text = without_placeholders(text);
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.iter().all(|t| is_class(t)) {
        tokens.into_iter().map(str::to_owned).collect()
    } else {
        Vec::new()
    }
}

/// The class names of the quoted strings of `dash.js` (`live.className = "grn"`).
pub fn js_classes(js: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut chars = js.char_indices();
    while let Some((start, c)) = chars.next() {
        if c != '"' && c != '\'' {
            continue;
        }
        let mut end = start + 1;
        let mut escaped = false;
        for (i, d) in chars.by_ref() {
            end = i;
            if escaped {
                escaped = false;
            } else if d == '\\' {
                escaped = true;
            } else if d == c || d == '\n' {
                break;
            }
        }
        out.extend(class_tokens(&js[start + 1..end.max(start + 1)]));
    }
    out
}

/// `src` with its comments, inline test blocks and literal bodies blanked
/// (newlines kept, so offsets and lines still match).
fn code_view(src: &str, counts: &sloc::Counts) -> String {
    let mut bytes = src.as_bytes().to_vec();
    let ranges =
        counts.skipped.iter().cloned().chain(counts.literals.iter().map(|l| l.body.clone()));
    for r in ranges {
        for b in &mut bytes[r] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The class names in the literals of every `fn class` of a `ui` file
/// (`Kind::class`, a table column's, a log line's), with their offsets.
fn class_fn_names(view: &str, src: &str, counts: &sloc::Counts) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for (at, _) in view.match_indices("fn class(") {
        let Some(open) = view[at..].find('{').map(|i| at + i) else { continue };
        let mut depth = 0usize;
        let mut end = view.len();
        for (i, b) in view.bytes().enumerate().skip(open) {
            match b {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = i;
                        break;
                    }
                }
                _ => {}
            }
        }
        for l in counts.literals.iter().filter(|l| (open..end).contains(&l.body.start)) {
            let text = unescape(&src[l.body.clone()]);
            for class in class_tokens(&text).into_iter().chain(attr_classes(&text)) {
                out.push((class, l.body.start));
            }
        }
    }
    out
}

/// The 1-based line of byte `offset`.
pub fn line_of(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())].matches('\n').count() + 1
}
