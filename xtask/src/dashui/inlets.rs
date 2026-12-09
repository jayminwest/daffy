//! The ways markup could get into a page around the `ui` builders
//! (`spec/fleetd/dashboard-design.md`, invariant 8): an `Html` made outside
//! `ui/`, and a `ui` function that takes markup as a string. Both read
//! the code with its comments, test blocks and literal bodies blanked.

use std::ops::Range;

/// The names of the parameters that carry markup into a builder: a body,
/// a pane, a cell, a form, inner markup.
const MARKUP_PARAMS: &[&str] = &[
    "body", "html", "markup", "inner", "content", "pane", "main", "side", "cell", "form",
    "controls", "boxes",
];

/// The byte offsets in `view` (a page's code) of each `Html(` that makes
/// an `Html` (not `Value::Html(`, not `MyHtml(`) and of each
/// `Html::trusted(`, with the pattern.
pub fn constructions(view: &str) -> Vec<(usize, &'static str)> {
    let mut out: Vec<(usize, &'static str)> = view
        .match_indices(super::rust::TRUSTED)
        .map(|(at, _)| (at, super::rust::TRUSTED))
        .collect();
    for (at, _) in view.match_indices(HTML) {
        let before = view[..at].chars().next_back();
        if !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':') {
            out.push((at, HTML));
        }
    }
    out.sort_unstable();
    out
}

pub const HTML: &str = "Html(";

/// A builder's parameter that takes markup as a string: the offset of
/// its `fn`, the function's name, the parameter as written and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inlet {
    pub at: usize,
    pub name: String,
    pub param: String,
    pub why: &'static str,
}

/// Each string parameter of a builder in a `ui` file (a `pub` function
/// that returns `Html` or `Self`) that is named for markup (`body`,
/// `pane`, …) or that the function puts in its output unescaped (`{p}` in
/// a format string, a bare argument of `format!` or `write!`, `push_str(p)`,
/// `Html(p…)`).
/// `view` is the file's code with literal bodies blanked; `literals` the
/// literals' byte ranges and text.
pub fn string_markup_params(view: &str, literals: &[(Range<usize>, String)]) -> Vec<Inlet> {
    let mut out = Vec::new();
    for (at, _) in view.match_indices("fn ") {
        if view[..at].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let line_start = view[..at].rfind('\n').map_or(0, |i| i + 1);
        if !view[line_start..at].trim_start().starts_with("pub") {
            continue;
        }
        let rest = &view[at + 3..];
        let name: String =
            rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        let Some((params, after)) = params(rest) else { continue };
        let after_at = at + 3 + after;
        let Some(body) = body(view, after_at) else { continue };
        let returns = view[after_at..body.start].split_once("->").map(|(_, r)| r);
        if !returns.is_some_and(|r| matches!(r.split_whitespace().next(), Some("Html" | "Self"))) {
            continue;
        }
        for param in split_top(params) {
            let Some((pat, ty)) = param.split_once(':') else { continue };
            let pat = pat.trim().trim_start_matches("mut ").trim();
            if !is_string(ty) || pat.starts_with('_') {
                continue;
            }
            let why = if MARKUP_PARAMS.contains(&pat) {
                "named for markup"
            } else if unescaped(pat, &view[body.clone()], literals, body.start) {
                "put in the output unescaped"
            } else {
                continue;
            };
            out.push(Inlet { at, name: name.clone(), param: format!("{pat}: {}", ty.trim()), why });
        }
    }
    out
}

/// Whether parameter `p` goes into markup unescaped in `code` (a
/// function's body, literal bodies blanked; it starts at `from` in the
/// file): as `{p}` in a literal that writes markup, as a bare argument of
/// a `format!` or `write!` whose literal writes markup, in `push_str(p)`,
/// or in `Html(p…)`. A `p` shadowed by `let p = escape(…)` is escaped.
fn unescaped(p: &str, code: &str, literals: &[(Range<usize>, String)], from: usize) -> bool {
    if code.contains(&format!("let {p} = escape(")) {
        return false;
    }
    let ours = || literals.iter().filter(|(r, _)| (from..from + code.len()).contains(&r.start));
    let markup = |t: &str| t.contains('<');
    let inline = ours().any(|(_, t)| {
        markup(t) && (t.contains(&format!("{{{p}}}")) || t.contains(&format!("{{{p}:")))
    });
    inline
        || code.match_indices(p).any(|(i, _)| {
            let before = code[..i].trim_end_matches('&').trim_end();
            let after = code[i + p.len()..].trim_start();
            let whole = !code[..i]
                .ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.')
                && !after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_');
            let argument = before.ends_with(',')
                && (after.starts_with(',') || after.starts_with(')'))
                && format_open(&code[..i]).is_some_and(|open| {
                    ours().find(|(r, _)| r.start > from + open).is_some_and(|(_, t)| markup(t))
                });
            let pushed = ["push_str(", "Html("].iter().any(|f| before.ends_with(f));
            whole && (argument || pushed)
        })
}

/// The offset of the `(` of the `format!`, `write!` or `writeln!` whose
/// arguments the end of `code` is inside.
fn format_open(code: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in code.char_indices().rev() {
        match c {
            ')' => depth += 1,
            '(' if depth == 0 => {
                let ok = ["format!", "write!", "writeln!"].iter().any(|m| code[..i].ends_with(m));
                return ok.then_some(i);
            }
            '(' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The byte range in `view` of the body of the function whose signature
/// ends at `from`: its braces' inside; `None` for a declaration with none.
fn body(view: &str, from: usize) -> Option<Range<usize>> {
    let open = from + view[from..].find(['{', ';'])?;
    if view.as_bytes()[open] == b';' {
        return None;
    }
    let mut depth = 0usize;
    for (i, b) in view.bytes().enumerate().skip(open) {
        match b {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + 1..i);
                }
            }
            _ => {}
        }
    }
    None
}

/// The text between the parentheses of the parameter list of `rest` (a
/// function's name onward), past any generics, and the offset after them.
fn params(rest: &str) -> Option<(&str, usize)> {
    let mut angle = 0usize;
    for (i, c) in rest.char_indices() {
        match c {
            '<' => angle += 1,
            '>' => angle = angle.saturating_sub(1),
            '(' if angle == 0 => {
                let mut depth = 0usize;
                for (j, d) in rest[i..].char_indices() {
                    match d {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                return Some((&rest[i + 1..i + j], i + j + 1));
                            }
                        }
                        _ => {}
                    }
                }
                return None;
            }
            '{' | ';' => return None,
            _ => {}
        }
    }
    None
}

/// `s` split at its commas outside brackets.
fn split_top(s: &str) -> Vec<&str> {
    let (mut out, mut depth, mut start) = (Vec::new(), 0usize, 0);
    for (i, c) in s.char_indices() {
        match c {
            '(' | '<' | '[' => depth += 1,
            ')' | '>' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// Whether `ty` is a string: `&str` (any lifetime), `String`,
/// `&String`, an `impl` of `Into<String>`, `AsRef<str>` or `Display`, or
/// an `Option` of one.
pub fn is_string(ty: &str) -> bool {
    let ty = ty.split_whitespace().collect::<Vec<_>>().join(" ");
    let ty = ty.strip_prefix("Option<").and_then(|t| t.strip_suffix('>')).unwrap_or(&ty).trim();
    let mut bare = ty.trim_start_matches('&');
    if bare.starts_with('\'') {
        bare = bare.split_once(' ').map_or("", |(_, r)| r);
    }
    let bare = bare.trim_start_matches("mut ").trim();
    matches!(bare, "str" | "String")
        || ["impl Into<String>", "impl AsRef<str>", "impl Display", "impl fmt::Display"]
            .contains(&bare)
}
