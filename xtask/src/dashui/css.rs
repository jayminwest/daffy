//! The `daffy.css` half of `check:dash-ui`: its rules, their class and id
//! selectors, and the declarations invariant 10 holds to the tokens.

use std::collections::{BTreeMap, BTreeSet};

use super::CSS;
use super::rust::line_of;

/// One style rule: the at-rules around it (`@media (max-width: 699px)`),
/// its selector with spaces collapsed, its declarations and its line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub context: String,
    pub selector: String,
    pub decls: Vec<(String, String)>,
    pub line: usize,
}

/// One listed finding of the sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub section: &'static str,
    pub key: String,
    pub line: usize,
}

#[derive(Debug, Default)]
pub struct Sheet {
    pub rules: Vec<Rule>,
}

/// The rules of `css`. Comments are dropped; an at-rule with a block
/// (`@media`, `@container`) is the context of the rules in it.
pub fn parse(css: &str) -> Sheet {
    let text = without_comments(css);
    let mut sheet = Sheet::default();
    let mut contexts: Vec<String> = Vec::new();
    let (mut i, mut start) = (0, 0);
    let bytes = text.as_bytes();
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                let prelude = collapse(&text[start..i]);
                let lead = text[start..i].len() - text[start..i].trim_start().len();
                if prelude.starts_with('@') {
                    contexts.push(prelude);
                    i += 1;
                } else {
                    let end = text[i..].find('}').map_or(text.len(), |e| i + e);
                    sheet.rules.push(Rule {
                        context: contexts.join(" "),
                        selector: prelude,
                        decls: declarations(&text[i + 1..end]),
                        line: line_of(&text, start + lead),
                    });
                    i = end + 1;
                }
                start = i;
            }
            b'}' => {
                contexts.pop();
                i += 1;
                start = i;
            }
            b';' => {
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    sheet
}

impl Sheet {
    /// Every class selector, with where it is first.
    pub fn classes(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for r in &self.rules {
            for class in names(&r.selector, '.') {
                out.entry(class).or_insert_with(|| format!("{CSS}:{}", r.line));
            }
        }
        out
    }

    /// The rules keyed by a page's id, the spacing off the tokens, and the
    /// wrapping a rule that is not a component's sets (`vocab`: the spec's classes).
    pub fn findings(&self, vocab: &BTreeSet<String>) -> Vec<Finding> {
        let mut out = Vec::new();
        for r in &self.rules {
            let key = if r.context.is_empty() {
                r.selector.clone()
            } else {
                format!("{} {}", r.context, r.selector)
            };
            let mut push = |section, key: String| out.push(Finding { section, key, line: r.line });
            if !names(&r.selector, '#').is_empty() {
                push("id_rules", key.clone());
            }
            for (prop, value) in &r.decls {
                if is_spacing(prop) && !on_tokens(value) {
                    push("off_token_spacing", format!("{key} {{ {prop} }}"));
                }
            }
            let wraps = r.decls.iter().any(|(p, _)| p == "white-space" || p == "overflow-wrap");
            if wraps && !is_component(&r.selector, vocab) {
                push("page_wrap_rules", key.clone());
            }
        }
        out
    }
}

/// `css` with each comment blanked, newlines kept.
fn without_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(open) = rest.find("/*") {
        out.push_str(&rest[..open]);
        let close = rest[open + 2..].find("*/").map_or(rest.len(), |c| open + 2 + c + 2);
        out.extend(rest[open..close].chars().map(|c| if c == '\n' { '\n' } else { ' ' }));
        rest = &rest[close..];
    }
    out.push_str(rest);
    out
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn declarations(body: &str) -> Vec<(String, String)> {
    body.split(';')
        .filter_map(|d| d.split_once(':'))
        .map(|(p, v)| (p.trim().to_ascii_lowercase(), collapse(v)))
        .filter(|(p, _)| !p.is_empty())
        .collect()
}

/// The names after `sigil` (`.` a class, `#` an id) in `selector`,
/// outside attribute brackets.
pub fn names(selector: &str, sigil: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut bracket = 0usize;
    let mut chars = selector.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '[' => bracket += 1,
            ']' => bracket = bracket.saturating_sub(1),
            _ if c == sigil && bracket == 0 => {
                let mut name = String::new();
                while let Some(n) =
                    chars.next_if(|n| n.is_ascii_alphanumeric() || *n == '-' || *n == '_')
                {
                    name.push(n);
                }
                if name.starts_with(|n: char| n.is_ascii_alphabetic() || n == '_' || n == '-') {
                    out.push(name);
                }
            }
            _ => {}
        }
    }
    out
}

fn is_spacing(prop: &str) -> bool {
    ["padding", "margin"].iter().any(|p| prop == *p || prop.starts_with(&format!("{p}-")))
        || matches!(prop, "gap" | "row-gap" | "column-gap")
}

/// A spacing value is all tokens: `0`, `auto`, `var(--s1)` to
/// `var(--s5)`, `var(--indent)` (the indent of monospace text), or a
/// `calc` of those and plain numbers.
pub fn on_tokens(value: &str) -> bool {
    let value = value.trim_end_matches("!important").trim();
    let mut depth = 0usize;
    let mut parts = vec![String::new()];
    for c in value.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if c.is_whitespace() && depth == 0 {
            parts.push(String::new());
        } else if let Some(last) = parts.last_mut() {
            last.push(c);
        }
    }
    parts.iter().filter(|p| !p.is_empty()).all(|p| token(p))
}

fn token(p: &str) -> bool {
    const TOKENS: &[&str] =
        &["var(--s1)", "var(--s2)", "var(--s3)", "var(--s4)", "var(--s5)", "var(--indent)"];
    if matches!(p, "0" | "auto" | "inherit" | "initial" | "unset") || TOKENS.contains(&p) {
        return true;
    }
    if let Some(inner) = p.strip_prefix("calc(") {
        let mut rest = inner.to_owned();
        for t in TOKENS {
            rest = rest.replace(t, "");
        }
        return rest.chars().all(|c| c.is_ascii_digit() || " .+-*/()".contains(c));
    }
    false
}

/// A component's rule: each selector of the list names a class, and every
/// class it names is in the spec's vocabulary, and no id.
fn is_component(selector: &str, vocab: &BTreeSet<String>) -> bool {
    selector.split(',').all(|part| {
        let classes = names(part, '.');
        !classes.is_empty()
            && classes.iter().all(|c| vocab.contains(c))
            && names(part, '#').is_empty()
    })
}
