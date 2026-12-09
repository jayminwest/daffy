//! `procedure::parse` (`core/procedure.md`, "The file"): the header
//! `export const meta = <literal>;`, read with no JS runtime (invariant 1).

use std::collections::BTreeMap;

use super::fields;
use super::literal::{Cursor, LitError, Node, Pos, after_value};
use super::meta::{Meta, MetaError};

/// A procedure file's header, read.
#[derive(Debug, Clone, PartialEq)]
pub struct Procedure {
    /// The meta fields, with their defaults.
    pub meta: Meta,
    /// The byte offset where the script starts: just past the header.
    pub script: usize,
    /// Where each given field's value starts, by dotted name
    /// (`limits.timeout`, `trigger.agents[0]`): for the errors of checks
    /// made after the parse.
    at: BTreeMap<String, Pos>,
}

impl Procedure {
    /// Where `field`'s value starts, or the header's start for a field the
    /// text does not give.
    #[must_use]
    pub fn pos(&self, field: &str) -> Pos {
        self.at.get(field).copied().unwrap_or(Pos { line: 1, col: 1 })
    }

    /// An error about `field`, at its value.
    #[must_use]
    pub fn error(
        &self,
        field: &str,
        problem: impl Into<String>,
        valid: Option<String>,
    ) -> MetaError {
        MetaError::new(field, self.pos(field), problem, valid)
    }
}

/// The header of a procedure file: its `meta` literal, then the fields.
/// Runs no JS: an expression in the literal is an error, not a value.
///
/// # Errors
///
/// Every [`MetaError`]: one for a header that is not a literal, else one
/// per bad field.
pub fn parse(text: &str) -> Result<Procedure, Vec<MetaError>> {
    let (node, script) =
        header(text).map_err(|e| vec![MetaError::new("", e.pos, e.problem, None)])?;
    let (meta, at) = fields::meta(&node)?;
    Ok(Procedure { meta, script, at })
}

fn no_header(pos: Pos) -> LitError {
    LitError {
        pos,
        problem: "a procedure starts with \u{60}export const meta = {...};\u{60}: only comments may come before it".into(),
    }
}

/// The literal and the offset just past the header.
fn header(text: &str) -> Result<(Node, usize), LitError> {
    let mut c = Cursor::new(text);
    for word in ["export", "const", "meta"] {
        c.skip_trivia()?;
        let pos = c.pos();
        if c.word() != Some(word) {
            return Err(no_header(pos));
        }
    }
    c.skip_trivia()?;
    let pos = c.pos();
    if c.bump() != Some('=') || c.peek() == Some('=') {
        return Err(no_header(pos));
    }
    let node = c.value(0)?;
    let end = c.offset();
    c.skip_trivia()?;
    let pos = c.pos();
    match c.peek() {
        Some(';') => {
            c.bump();
            Ok((node, c.offset()))
        }
        Some(ch) => match after_value(pos, ch) {
            Some(e) => Err(e),
            None => Ok((node, end)),
        },
        None => Ok((node, end)),
    }
}
