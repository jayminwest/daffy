//! The operators (`fleetd/auth.md`, "Operators"): the exe.dev user ids that
//! may use the dashboard, each with its [`Role`], from `daffy.fleet.operators`
//! (fleetd `--operators`) and from [`OPERATORS_FILE`] in fleetd's data
//! directory, both together. An entry is `"<id>"` (a full operator) or
//! `"<id> ro"` (a read-only one, daffy-980b67); a blank line and a line that
//! starts with `#` add nothing.
//!
//! - Any other role word or extra field (`"<id> readonly"`, `"<id> ro extra"`)
//!   is an [`EntryError`], which fails fleetd's start: a typo never silently
//!   grants a write or drops a line.
//! - An id listed twice with different roles is read-only: the two sources
//!   merge, and `ro` wins (fail-closed).

use std::collections::BTreeMap;

/// The file in fleetd's data directory that lists the operators, so that
/// their exe.dev user ids stay out of the flake.
pub const OPERATORS_FILE: &str = "operators";

/// An operator's role across the whole dashboard: full, or read-only
/// (`fleetd/auth.md`, "Not in scope": no per-agent or per-action roles).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Every dashboard path, and every write the `Origin` check allows.
    Full,
    /// Every dashboard path with `GET` or `HEAD`; any other method is
    /// [`Refusal::ReadOnly`](super::Refusal::ReadOnly).
    ReadOnly,
}

/// A malformed entry of `--operators` or of [`OPERATORS_FILE`]: a role word
/// that is not `ro`, or an extra field.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("\"{entry}\" is not an operator entry (\"<id>\" or \"<id> ro\")")]
pub struct EntryError {
    /// The entry as written, trimmed.
    pub entry: String,
}

/// The operators: the exe.dev user ids that may use the dashboard, each with
/// its [`Role`]. An id listed twice with different roles is read-only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Operators(BTreeMap<String, Role>);

impl Operators {
    /// The operators of `ids`, each a full operator.
    #[must_use]
    pub fn full<I, S>(ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut ops = Self::default();
        for id in ids {
            ops.insert(id.as_ref().trim().to_owned(), Role::Full);
        }
        ops
    }

    /// Adds `entry`: one `--operators` item or one line of
    /// [`OPERATORS_FILE`], `"<id>"` or `"<id> ro"`, with ASCII whitespace
    /// trimmed. A blank entry or a `#` comment adds nothing; an id added
    /// twice with different roles is read-only.
    ///
    /// # Errors
    ///
    /// [`EntryError`] for another role word (`"<id> readonly"`) or an extra
    /// field (`"<id> ro extra"`).
    pub fn add(&mut self, entry: &str) -> Result<(), EntryError> {
        let Some((id, role)) = parse(entry)? else { return Ok(()) };
        self.insert(id, role);
        Ok(())
    }

    /// Adds each item of `items` (the `--operators` flag), as [`Self::add`].
    ///
    /// # Errors
    ///
    /// The [`EntryError`] of the first malformed item.
    pub fn add_items(&mut self, items: &[String]) -> Result<(), EntryError> {
        items.iter().try_for_each(|item| self.add(item))
    }

    /// Adds each line of `text` (the [`OPERATORS_FILE`]), as [`Self::add`].
    ///
    /// # Errors
    ///
    /// The [`EntryError`] of the first malformed line.
    pub fn add_text(&mut self, text: &str) -> Result<(), EntryError> {
        text.lines().try_for_each(|line| self.add(line))
    }

    /// `true` when `id` is an operator, full or read-only.
    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    /// `true` when `id` is an operator that may only read the dashboard.
    #[must_use]
    pub fn read_only(&self, id: &str) -> bool {
        self.0.get(id) == Some(&Role::ReadOnly)
    }

    /// Adds `id` with `role`; a read-only role wins over a full one.
    fn insert(&mut self, id: String, role: Role) {
        let read_only = role == Role::ReadOnly || self.0.get(&id) == Some(&Role::ReadOnly);
        self.0.insert(id, if read_only { Role::ReadOnly } else { Role::Full });
    }
}

/// `entry` as its id and role; `None` for a blank entry or a `#` comment.
fn parse(entry: &str) -> Result<Option<(String, Role)>, EntryError> {
    let entry = entry.trim();
    if entry.is_empty() || entry.starts_with('#') {
        return Ok(None);
    }
    let mut fields = entry.split_ascii_whitespace();
    let Some(id) = fields.next() else { return Ok(None) };
    match (fields.next(), fields.next()) {
        (None, _) => Ok(Some((id.to_owned(), Role::Full))),
        (Some("ro"), None) => Ok(Some((id.to_owned(), Role::ReadOnly))),
        _ => Err(EntryError { entry: entry.to_owned() }),
    }
}
