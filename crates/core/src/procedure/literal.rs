//! The `meta` literal (`core/procedure.md`, "The meta literal"): a JSON
//! value with a few JS forms (identifier keys, single quotes, trailing
//! commas, comments). A parser of its own reads it, so reading a header
//! runs no JS (K1): anything that would need evaluating is an error with
//! its line and column, not a value.

use serde_json::{Map, Number, Value};

/// How deep arrays and objects may nest.
const MAX_DEPTH: usize = 64;

/// The sentence that ends every error about an expression in `meta`.
const LITERAL_ONLY: &str = "meta must be a literal: no expressions, variables or template strings";

/// A line and a column, both from 1. The column counts characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

/// One value of the literal, and where it starts.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub pos: Pos,
    pub lit: Lit,
}

/// A value of the literal. An object keeps its keys in the order written.
#[derive(Debug, Clone, PartialEq)]
pub enum Lit {
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Node>),
    Object(Vec<(Key, Node)>),
}

/// An object's key, and where it starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub name: String,
    pub pos: Pos,
}

/// Text that is not a literal: where, and what is wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LitError {
    pub pos: Pos,
    pub problem: String,
}

impl Node {
    /// The value as JSON.
    #[must_use]
    pub fn to_json(&self) -> Value {
        match &self.lit {
            Lit::Null => Value::Null,
            Lit::Bool(b) => Value::Bool(*b),
            Lit::Number(n) => Value::Number(n.clone()),
            Lit::String(s) => Value::String(s.clone()),
            Lit::Array(items) => Value::Array(items.iter().map(Self::to_json).collect()),
            Lit::Object(fields) => {
                let map: Map<String, Value> =
                    fields.iter().map(|(k, v)| (k.name.clone(), v.to_json())).collect();
                Value::Object(map)
            }
        }
    }
}

fn expression(pos: Pos, what: &str) -> LitError {
    LitError { pos, problem: format!("{what}. {LITERAL_ONLY}") }
}

fn plain(pos: Pos, problem: impl Into<String>) -> LitError {
    LitError { pos, problem: problem.into() }
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == '$'
}

fn is_ident(c: char) -> bool {
    is_ident_start(c) || c.is_ascii_digit()
}

/// What a character after a whole value means: it would continue an
/// expression, so the value is not a literal.
pub(super) fn after_value(pos: Pos, c: char) -> Option<LitError> {
    let what = match c {
        '(' => "a call is not a value",
        '.' => "a member access is not a value",
        '[' => "an index is not a value",
        '\u{60}' => "a template string is not a value",
        '+' | '-' | '*' | '/' | '%' | '?' | ':' | '&' | '|' | '<' | '>' | '!' | '=' | '^' | '~' => {
            "an operator is not allowed"
        }
        _ => return None,
    };
    Some(expression(pos, what))
}

/// A reader over the text, tracking the line and column.
pub(super) struct Cursor<'a> {
    text: &'a str,
    at: usize,
    pos: Pos,
}

impl<'a> Cursor<'a> {
    pub(super) fn new(text: &'a str) -> Self {
        Self { text, at: 0, pos: Pos { line: 1, col: 1 } }
    }

    pub(super) fn pos(&self) -> Pos {
        self.pos
    }

    /// The byte offset of the next character.
    pub(super) fn offset(&self) -> usize {
        self.at
    }

    pub(super) fn peek(&self) -> Option<char> {
        self.text[self.at..].chars().next()
    }

    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    pub(super) fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        if c == '\n' {
            self.pos.line += 1;
            self.pos.col = 1;
        } else {
            self.pos.col += 1;
        }
        Some(c)
    }

    /// Skips white space and comments.
    pub(super) fn skip_trivia(&mut self) -> Result<(), LitError> {
        loop {
            let rest = self.rest();
            if rest.starts_with("//") {
                while self.peek().is_some_and(|c| c != '\n') {
                    self.bump();
                }
            } else if rest.starts_with("/*") {
                let start = self.pos;
                self.bump();
                self.bump();
                while !self.rest().starts_with("*/") {
                    if self.bump().is_none() {
                        return Err(plain(start, "a /* comment is not closed"));
                    }
                }
                self.bump();
                self.bump();
            } else if self.peek().is_some_and(|c| c.is_whitespace() || c == '\u{feff}') {
                self.bump();
            } else {
                return Ok(());
            }
        }
    }

    /// An identifier (or a keyword), if one starts here.
    pub(super) fn word(&mut self) -> Option<&'a str> {
        if !self.peek().is_some_and(is_ident_start) {
            return None;
        }
        let start = self.at;
        while self.peek().is_some_and(is_ident) {
            self.bump();
        }
        Some(&self.text[start..self.at])
    }

    /// One value, after any trivia.
    pub(super) fn value(&mut self, depth: usize) -> Result<Node, LitError> {
        self.skip_trivia()?;
        let pos = self.pos;
        if depth > MAX_DEPTH {
            return Err(plain(pos, format!("meta nests deeper than {MAX_DEPTH} levels")));
        }
        let lit = match self.peek() {
            Some('{') => self.object(depth)?,
            Some('[') => self.array(depth)?,
            Some(q @ ('"' | '\'')) => Lit::String(self.string(q)?),
            Some(c) if c == '-' || c.is_ascii_digit() => Lit::Number(self.number()?),
            Some(c) if is_ident_start(c) => self.keyword(pos)?,
            Some('\u{60}') => return Err(expression(pos, "a template string is not a value")),
            Some('(') => {
                return Err(expression(pos, "an expression in parentheses is not a value"));
            }
            Some('.') if self.rest().starts_with("...") => {
                return Err(expression(pos, "a spread is not allowed"));
            }
            Some('.' | '+') => {
                return Err(plain(pos, "a number is in JSON form, for example 0.5 or 2"));
            }
            Some(c) => match after_value(pos, c) {
                Some(e) => return Err(e),
                None => return Err(plain(pos, format!("expected a value, found {c:?}"))),
            },
            None => return Err(plain(pos, "meta ends before its value")),
        };
        Ok(Node { pos, lit })
    }

    fn keyword(&mut self, pos: Pos) -> Result<Lit, LitError> {
        match self.word().unwrap_or_default() {
            "true" => Ok(Lit::Bool(true)),
            "false" => Ok(Lit::Bool(false)),
            "null" => Ok(Lit::Null),
            "function" | "async" | "class" => Err(expression(pos, "a function is not a value")),
            "new" => Err(expression(pos, "a constructor call is not a value")),
            _ => Err(expression(pos, "an identifier is not a value")),
        }
    }

    /// What follows an item of an array or object: a comma or the close.
    /// True at the close.
    fn separator(&mut self, close: char) -> Result<bool, LitError> {
        self.skip_trivia()?;
        let pos = self.pos;
        match self.peek() {
            Some(',') => {
                self.bump();
                Ok(false)
            }
            Some(c) if c == close => {
                self.bump();
                Ok(true)
            }
            Some(c) => Err(after_value(pos, c)
                .unwrap_or_else(|| plain(pos, format!("expected , or {close}, found {c:?}")))),
            None => Err(plain(pos, format!("meta ends before its {close}"))),
        }
    }

    fn array(&mut self, depth: usize) -> Result<Lit, LitError> {
        self.bump();
        let mut items = Vec::new();
        loop {
            self.skip_trivia()?;
            if self.peek() == Some(']') {
                self.bump();
                return Ok(Lit::Array(items));
            }
            if self.peek() == Some(',') {
                return Err(plain(self.pos, "an empty array element is not allowed"));
            }
            items.push(self.value(depth + 1)?);
            if self.separator(']')? {
                return Ok(Lit::Array(items));
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<Lit, LitError> {
        self.bump();
        let mut fields: Vec<(Key, Node)> = Vec::new();
        loop {
            self.skip_trivia()?;
            if self.peek() == Some('}') {
                self.bump();
                return Ok(Lit::Object(fields));
            }
            let key = self.key()?;
            if fields.iter().any(|(k, _)| k.name == key.name) {
                return Err(plain(key.pos, format!("the key {:?} is given twice", key.name)));
            }
            self.skip_trivia()?;
            match self.peek() {
                Some(':') => {
                    self.bump();
                }
                Some('(') => return Err(expression(self.pos, "a method is not a value")),
                Some(',' | '}') => {
                    return Err(expression(key.pos, "a shorthand property is not a value"));
                }
                _ => {
                    return Err(plain(
                        self.pos,
                        format!("expected : after the key {:?}", key.name),
                    ));
                }
            }
            let value = self.value(depth + 1)?;
            fields.push((key, value));
            if self.separator('}')? {
                return Ok(Lit::Object(fields));
            }
        }
    }

    fn key(&mut self) -> Result<Key, LitError> {
        let pos = self.pos;
        let name = match self.peek() {
            Some(q @ ('"' | '\'')) => self.string(q)?,
            Some(c) if is_ident_start(c) => self.word().unwrap_or_default().to_owned(),
            Some('[') => return Err(expression(pos, "a computed key is not allowed")),
            Some('.') if self.rest().starts_with("...") => {
                return Err(expression(pos, "a spread is not allowed"));
            }
            Some(c) => {
                return Err(plain(
                    pos,
                    format!("expected a key (a name or a quoted string), found {c:?}"),
                ));
            }
            None => return Err(plain(pos, "meta ends before its }")),
        };
        Ok(Key { name, pos })
    }

    fn string(&mut self, quote: char) -> Result<String, LitError> {
        let start = self.pos;
        self.bump();
        let mut out = String::new();
        loop {
            let pos = self.pos;
            match self.bump() {
                None | Some('\n' | '\r') => {
                    return Err(plain(start, "the string is not closed on its line"));
                }
                Some(c) if c == quote => return Ok(out),
                Some('\\') => out.push(self.escape(pos, quote)?),
                Some(c) if u32::from(c) < 0x20 => {
                    return Err(plain(
                        pos,
                        "a control character in a string must be an escape, for example \\n",
                    ));
                }
                Some(c) => out.push(c),
            }
        }
    }

    fn escape(&mut self, pos: Pos, quote: char) -> Result<char, LitError> {
        let c = match self.bump() {
            Some(c) if c == quote => c,
            Some(c @ ('"' | '\\' | '/')) => c,
            Some('b') => '\u{8}',
            Some('f') => '\u{c}',
            Some('n') => '\n',
            Some('r') => '\r',
            Some('t') => '\t',
            Some('u') => return self.unicode(pos),
            Some(c) => {
                return Err(plain(
                    pos,
                    format!(
                        "\\{c} is not a JSON escape; use \\\" \\\\ \\/ \\b \\f \\n \\r \\t or \\uXXXX"
                    ),
                ));
            }
            None => return Err(plain(pos, "the string is not closed on its line")),
        };
        Ok(c)
    }

    fn hex4(&mut self, pos: Pos) -> Result<u32, LitError> {
        let digits = self.rest().get(..4).filter(|d| d.chars().all(|c| c.is_ascii_hexdigit()));
        let Some(d) = digits.and_then(|d| u32::from_str_radix(d, 16).ok()) else {
            return Err(plain(pos, "\\u takes 4 hex digits"));
        };
        for _ in 0..4 {
            self.bump();
        }
        Ok(d)
    }

    fn unicode(&mut self, pos: Pos) -> Result<char, LitError> {
        let hi = self.hex4(pos)?;
        let code = if (0xD800..0xDC00).contains(&hi) {
            if !self.rest().starts_with("\\u") {
                return Err(plain(pos, "a high surrogate \\u escape needs its low surrogate"));
            }
            self.bump();
            self.bump();
            let lo = self.hex4(pos)?;
            if !(0xDC00..0xE000).contains(&lo) {
                return Err(plain(pos, "a high surrogate \\u escape needs its low surrogate"));
            }
            0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
        } else {
            hi
        };
        char::from_u32(code)
            .ok_or_else(|| plain(pos, "a lone surrogate \\u escape is not a character"))
    }

    fn digits(&mut self) -> usize {
        let mut n = 0;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.bump();
            n += 1;
        }
        n
    }

    fn number(&mut self) -> Result<Number, LitError> {
        let pos = self.pos;
        let start = self.at;
        let json_form = |p| plain(p, "a number is in JSON form, for example 0.5, 2 or 1e3");
        if self.peek() == Some('-') {
            self.bump();
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return Err(expression(pos, "an operator is not allowed"));
            }
        }
        let lead = self.peek();
        let int = self.digits();
        if lead == Some('0') && int > 1 {
            return Err(json_form(pos));
        }
        if self.peek() == Some('.') {
            self.bump();
            if self.digits() == 0 {
                return Err(json_form(pos));
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            if self.digits() == 0 {
                return Err(json_form(pos));
            }
        }
        if self.peek().is_some_and(|c| is_ident(c) || c == '.') {
            return Err(json_form(pos));
        }
        self.text[start..self.at]
            .parse::<Number>()
            .map_err(|_| plain(pos, "the number is out of range"))
    }
}
