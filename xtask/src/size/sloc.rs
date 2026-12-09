//! Line counts of one Rust source file: production SLOC and inline test lines.
//!
//! The scanner fails closed: only an inline `#[cfg(test)] mod name { ... }`
//! block (or a file-level `#![cfg(test)]`) counts as test code. Every other
//! `cfg(test)` item counts as production code.

use std::ops::Range;

/// What [`scan`] found in one file.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counts {
    /// Every string literal, in order (`check:dash-ui` reads them).
    pub literals: Vec<Literal>,
    /// The byte ranges of the comments and the inline test blocks.
    pub skipped: Vec<Range<usize>>,
    /// Non-blank, non-comment lines outside inline test blocks.
    pub prod: u64,
    /// Every line of the inline test blocks, comments and blanks included.
    pub test: u64,
    /// The `#[cfg(test)] mod name;` declarations at any depth.
    pub test_mods: Vec<TestMod>,
}

/// One string literal: the 1-based line it starts on, its body's byte
/// range in the source (quotes and `r#` excluded, escapes as written) and
/// whether it is in an inline test block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Literal {
    pub line: usize,
    pub body: Range<usize>,
    pub test: bool,
}

/// One `#[cfg(test)] mod name;` declaration, with its `#[path]` if it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestMod {
    pub name: String,
    pub path: Option<String>,
}

#[must_use]
pub fn scan(src: &str) -> Counts {
    Scanner::new(src.as_bytes()).run()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Code,
    BlockComment(usize),
    String,
    RawString(usize),
}

/// What follows a `#[cfg(test)]` attribute.
enum Target {
    Inline,
    File(TestMod),
}

struct Scanner<'a> {
    bytes: &'a [u8],
    i: usize,
    mode: Mode,
    brace_depth: usize,
    /// The brace depth at which the current test block ends.
    test_until: Option<usize>,
    line_has_prod: bool,
    line_has_test: bool,
    /// The current 1-based line.
    line: usize,
    /// Where the open literal's body starts, and its line.
    literal: (usize, usize),
    /// Where the open block comment and the open test block start.
    comment_from: usize,
    test_from: usize,
    out: Counts,
}

impl<'a> Scanner<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            i: 0,
            mode: Mode::Code,
            brace_depth: 0,
            test_until: None,
            line_has_prod: false,
            line_has_test: false,
            line: 1,
            literal: (0, 0),
            comment_from: 0,
            test_from: 0,
            out: Counts::default(),
        }
    }

    fn run(mut self) -> Counts {
        while self.i < self.bytes.len() {
            match self.mode {
                Mode::Code => self.step_code(),
                Mode::BlockComment(d) => self.step_block_comment(d),
                Mode::String => self.step_string(),
                Mode::RawString(h) => self.step_raw_string(h),
            }
        }
        if !self.bytes.ends_with(b"\n") {
            self.flush_line();
        }
        if self.test_until.is_some() {
            self.out.skipped.push(self.test_from..self.bytes.len());
        }
        self.out
    }

    fn mark_code(&mut self) {
        if self.test_until.is_some() {
            self.line_has_test = true;
        } else {
            self.line_has_prod = true;
        }
    }

    fn flush_line(&mut self) {
        if self.line_has_prod {
            self.out.prod += 1;
        } else if self.line_has_test || self.test_until.is_some() {
            self.out.test += 1;
        }
        self.line_has_prod = false;
        self.line_has_test = false;
        self.line += 1;
    }

    /// Records the literal whose body ends at `end`.
    fn close_literal(&mut self, end: usize) {
        let (start, line) = self.literal;
        let test = self.test_until.is_some();
        self.out.literals.push(Literal { line, body: start..end, test });
    }

    fn starts_with(&self, needle: &[u8]) -> bool {
        self.bytes[self.i..].starts_with(needle)
    }

    fn step_code(&mut self) {
        if self.starts_with(b"//") {
            let from = self.i;
            while self.i < self.bytes.len() && self.bytes[self.i] != b'\n' {
                self.i += 1;
            }
            self.out.skipped.push(from..self.i);
            return;
        }
        if self.starts_with(b"/*") {
            self.comment_from = self.i;
            self.mode = Mode::BlockComment(1);
            self.i += 2;
            return;
        }
        if self.try_raw_string() || self.try_cfg_test() || self.try_char_literal() {
            return;
        }
        let b = self.bytes[self.i];
        self.i += 1;
        match b {
            b'\n' => self.flush_line(),
            b' ' | b'\t' | b'\r' => {}
            b'"' => {
                self.mark_code();
                self.literal = (self.i, self.line);
                self.mode = Mode::String;
            }
            b'{' => {
                self.brace_depth += 1;
                self.mark_code();
            }
            b'}' => self.on_close_brace(),
            _ => self.mark_code(),
        }
    }

    fn on_close_brace(&mut self) {
        self.mark_code();
        self.brace_depth = self.brace_depth.saturating_sub(1);
        if self.test_until == Some(self.brace_depth) {
            self.test_until = None;
            self.out.skipped.push(self.test_from..self.i);
        }
    }

    fn step_block_comment(&mut self, depth: usize) {
        if self.starts_with(b"/*") {
            self.mode = Mode::BlockComment(depth + 1);
            self.i += 2;
        } else if self.starts_with(b"*/") {
            self.mode = if depth == 1 { Mode::Code } else { Mode::BlockComment(depth - 1) };
            self.i += 2;
            if depth == 1 {
                self.out.skipped.push(self.comment_from..self.i);
            }
        } else {
            let nl = self.bytes[self.i] == b'\n';
            self.i += 1;
            if nl {
                self.flush_line();
            }
        }
    }

    fn step_string(&mut self) {
        let b = self.bytes[self.i];
        if b == b'\\' && self.i + 1 < self.bytes.len() {
            let nl = self.bytes[self.i + 1] == b'\n';
            self.mark_code();
            self.i += 2;
            if nl {
                self.flush_line();
            }
            return;
        }
        self.i += 1;
        match b {
            b'\n' => self.flush_line(),
            b'"' => {
                self.mark_code();
                self.close_literal(self.i - 1);
                self.mode = Mode::Code;
            }
            b' ' | b'\t' | b'\r' => {}
            _ => self.mark_code(),
        }
    }

    fn step_raw_string(&mut self, hashes: usize) {
        let b = self.bytes[self.i];
        if b == b'"'
            && self.bytes[self.i + 1..].iter().take(hashes).filter(|&&c| c == b'#').count()
                == hashes
        {
            self.mark_code();
            self.close_literal(self.i);
            self.i += 1 + hashes;
            self.mode = Mode::Code;
            return;
        }
        self.i += 1;
        if b == b'\n' {
            self.flush_line();
        } else if !matches!(b, b' ' | b'\t' | b'\r') {
            self.mark_code();
        }
    }

    fn try_raw_string(&mut self) -> bool {
        if self.bytes[self.i] != b'r' {
            return false;
        }
        let mut j = self.i + 1;
        while j < self.bytes.len() && self.bytes[j] == b'#' {
            j += 1;
        }
        if j < self.bytes.len() && self.bytes[j] == b'"' {
            self.mark_code();
            self.mode = Mode::RawString(j - self.i - 1);
            self.literal = (j + 1, self.line);
            self.i = j + 1;
            return true;
        }
        false
    }

    fn try_char_literal(&mut self) -> bool {
        if self.bytes[self.i] != b'\'' {
            return false;
        }
        let Some(len) = char_literal_len(&self.bytes[self.i + 1..]) else { return false };
        self.mark_code();
        self.i += len;
        true
    }

    /// Starts a test block at `#[cfg(test)] mod name {` or a file-level
    /// `#![cfg(test)]`, and records `#[cfg(test)] mod name;`. Consumes
    /// nothing otherwise, so the attribute counts as production code.
    fn try_cfg_test(&mut self) -> bool {
        let inner = self.starts_with(b"#![");
        if self.test_until.is_some() || !(inner || self.starts_with(b"#[")) {
            return false;
        }
        let open = self.i + if inner { 2 } else { 1 };
        let Some(end) = find_bracket_end(self.bytes, open) else { return false };
        if !is_cfg_test(std::str::from_utf8(&self.bytes[open + 1..end]).unwrap_or("")) {
            return false;
        }
        let until = if inner {
            (self.brace_depth == 0).then_some(usize::MAX)
        } else {
            match test_mod_after(self.bytes, end + 1) {
                Some(Target::Inline) => Some(self.brace_depth),
                Some(Target::File(decl)) => {
                    self.out.test_mods.push(decl);
                    None
                }
                None => None,
            }
        };
        if until.is_none() {
            return false;
        }
        self.test_until = until;
        self.test_from = self.i;
        self.line_has_test = true;
        self.i = end + 1;
        true
    }
}

/// The length of the char literal whose opening quote precedes `rest`, both
/// quotes included; `None` for a lifetime or a label.
fn char_literal_len(rest: &[u8]) -> Option<usize> {
    let first = *rest.first()?;
    if first == b'\\' {
        let body = rest.get(2..)?;
        let close = body.iter().take_while(|&&c| c != b'\n').position(|&c| c == b'\'')?;
        return Some(close + 4);
    }
    if first == b'\'' || first == b'\n' {
        return None;
    }
    let width = match first {
        0..=0x7f => 1,
        0x80..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    };
    (rest.get(width) == Some(&b'\'')).then_some(width + 2)
}

/// The index of the `]` that closes the `[` at `open`.
fn find_bracket_end(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_str = false;
    let mut j = open;
    while j < bytes.len() {
        let b = bytes[j];
        if in_str {
            if b == b'\\' {
                j += 2;
                continue;
            }
            in_str = b != b'"';
        } else if b == b'"' {
            in_str = true;
        } else if b == b'[' {
            depth += 1;
        } else if b == b']' {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(j);
            }
        }
        j += 1;
    }
    None
}

/// True for `cfg(test)` and for `cfg(all(...))` with `test` as a direct argument.
fn is_cfg_test(attr: &str) -> bool {
    let compact: String = attr.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let Some(pred) = compact.strip_prefix("cfg(").and_then(|s| s.strip_suffix(')')) else {
        return false;
    };
    if pred == "test" {
        return true;
    }
    let Some(args) = pred.strip_prefix("all(").and_then(|s| s.strip_suffix(')')) else {
        return false;
    };
    let mut depth = 0usize;
    args.split(|c| {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        c == ',' && depth == 0
    })
    .any(|arg| arg == "test")
}

/// What the attributes that end before `i` apply to, if that is a module.
fn test_mod_after(b: &[u8], mut i: usize) -> Option<Target> {
    let mut path = None;
    loop {
        i = skip_trivia(b, i);
        if !b.get(i..)?.starts_with(b"#[") {
            break;
        }
        let end = find_bracket_end(b, i + 1)?;
        if let Some(p) = path_attr(std::str::from_utf8(&b[i + 2..end]).ok()?) {
            path = Some(p);
        }
        i = end + 1;
    }
    i = skip_visibility(b, i);
    if !b.get(i..)?.starts_with(b"mod") || !b.get(i + 3)?.is_ascii_whitespace() {
        return None;
    }
    i = skip_trivia(b, i + 3);
    let start = i;
    while b.get(i).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
        i += 1;
    }
    let name = std::str::from_utf8(&b[start..i]).ok().filter(|n| !n.is_empty())?.to_owned();
    match b.get(skip_trivia(b, i))? {
        b'{' => Some(Target::Inline),
        b';' => Some(Target::File(TestMod { name, path })),
        _ => None,
    }
}

/// The value of a `path = "..."` attribute body.
fn path_attr(body: &str) -> Option<String> {
    let value = body.trim().strip_prefix("path")?.trim_start().strip_prefix('=')?.trim();
    Some(value.strip_prefix('"')?.strip_suffix('"')?.to_owned())
}

/// The index after the whitespace and comments at `i`.
fn skip_trivia(b: &[u8], mut i: usize) -> usize {
    loop {
        let rest = b.get(i..).unwrap_or_default();
        if rest.first().is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        } else if rest.starts_with(b"//") {
            i += rest.iter().position(|&c| c == b'\n').unwrap_or(rest.len());
        } else if rest.starts_with(b"/*") {
            i += rest.windows(2).position(|w| w == b"*/").map_or(rest.len(), |p| p + 2);
        } else {
            return i;
        }
    }
}

/// The index after `pub` or `pub(...)` at `i`, or `i`.
fn skip_visibility(b: &[u8], i: usize) -> usize {
    let rest = b.get(i..).unwrap_or_default();
    if !rest.starts_with(b"pub")
        || rest.get(3).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
    {
        return i;
    }
    let mut j = skip_trivia(b, i + 3);
    if b.get(j) == Some(&b'(') {
        j += b[j..].iter().position(|&c| c == b')').map_or(0, |p| p + 1);
    }
    skip_trivia(b, j)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(src: &str) -> (u64, u64) {
        let c = scan(src);
        (c.prod, c.test)
    }

    #[test]
    fn counts_code_lines_and_not_comments_or_blanks() {
        let src = r##"
//! Module doc
// line comment
/* block /* nested */ comment */

pub fn answer() -> u64 {
    let s = "/* not a comment */ // still code";
    let r = r#"raw " /* not comment */ "#;
    let c = '"';
    let q = ['\'', '{', 'é'];
    let _life: &'static str = "ok";
    42
}
"##;
        assert_eq!(counts(src), (8, 0));
    }

    #[test]
    fn counts_multiline_strings_and_skips_multiline_comments() {
        let src =
            "/* a\n   b */\npub const S: &str = \"x\\\"\\\ny\";\nconst R: &str = r\"a\nb\";\n";
        assert_eq!(counts(src), (4, 0));
    }

    #[test]
    fn an_inline_test_module_counts_as_test_lines_with_its_comments_and_blanks() {
        let src = "fn real() {}\n\n#[cfg(test)]\n#[expect(clippy::unwrap_used, reason = \"t\")]\npub(crate) mod tests {\n    // note\n\n    fn t() {\n        let x = \"{\";\n    }\n}\nfn after() {}\n";
        assert_eq!(counts(src), (2, 9));
        assert_eq!(counts("#[cfg(all(unix, test))]\nmod t {\n    fn a() {}\n}\n"), (0, 4));
    }

    #[test]
    fn a_file_level_cfg_test_makes_every_later_line_a_test_line() {
        assert_eq!(counts("#![cfg(test)]\n\nfn a() {}\nfn b() {}"), (0, 4));
        assert_eq!(counts("mod m {\n    #![cfg(test)]\n    fn a() {}\n}\n"), (4, 0));
    }

    #[test]
    fn cfg_test_on_anything_but_a_module_counts_as_production() {
        for (src, prod) in [
            ("#[cfg(test)]\nfn f(x: [u8; 3]) {\n    a();\n}\n", 4),
            ("#[cfg(test)]\nuse a::{b, c};\nfn f() {}\n", 3),
            ("enum E {\n    A,\n    #[cfg(test)]\n    B,\n}\nfn real() {\n    one();\n}\n", 8),
            ("struct S {\n    #[cfg(test)]\n    t: u8,\n}\nfn real() {\n    one();\n}\n", 7),
            (
                "fn f(x: E) {\n    match x {\n        #[cfg(test)]\n        E::T => 1,\n    };\n}\n",
                6,
            ),
            ("#[cfg(all(unix, any(feature = \"x\", test)))]\nmod m {\n    fn a() {}\n}\n", 4),
            ("#[cfg(not(test))]\nmod m {\n    fn a() {}\n}\n", 4),
            ("#[cfg(test)]\nimpl X {\n    fn a() {}\n}\n", 4),
        ] {
            assert_eq!(counts(src), (prod, 0), "{src}");
        }
    }

    #[test]
    fn records_cfg_test_module_declarations_and_counts_them_as_production() {
        let src = "#[cfg(test)]\nmod tests;\n\n#[cfg(test)]\n#[path = \"x_tests.rs\"]\npub mod more;\nmod real;\n";
        let c = scan(src);
        assert_eq!((c.prod, c.test), (6, 0));
        assert_eq!(
            c.test_mods,
            [
                TestMod { name: "tests".to_owned(), path: None },
                TestMod { name: "more".to_owned(), path: Some("x_tests.rs".to_owned()) },
            ]
        );
    }

    #[test]
    fn records_literals_with_their_lines_and_the_comments_and_test_blocks() {
        let src = "// a \"b\"\nfn f() {\n    g(\"x\\\"y\", r#\"<p class=\"z\">\"#);\n}\n/* c */\n#[cfg(test)]\nmod t {\n    const S: &str = \"t\";\n}\n";
        let c = scan(src);
        let lits: Vec<(&str, usize, bool)> =
            c.literals.iter().map(|l| (&src[l.body.clone()], l.line, l.test)).collect();
        assert_eq!(lits, [("x\\\"y", 3, false), ("<p class=\"z\">", 3, false), ("t", 8, true)]);
        let skipped: Vec<&str> = c.skipped.iter().map(|r| &src[r.clone()]).collect();
        assert_eq!(skipped[..2], ["// a \"b\"", "/* c */"]);
        assert!(skipped[2].starts_with("#[cfg(test)]") && skipped[2].ends_with('}'), "{skipped:?}");
    }
}
