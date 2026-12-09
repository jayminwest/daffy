//! Grants (`fleetd/gateway.md`, "Tables"): the [`Pattern`] of a
//! `tool_grants` row and [`status`], pure over one agent's rows. fleetd's
//! gateway owns the table and its writes.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::Timestamp;
use crate::log::utc;

/// The most characters an MCP tool name has.
const NAME_MAX: usize = 128;

/// A grant pattern: `<backend>.<name>` (one tool) or `<backend>.*` (every
/// tool of the backend). Valid by construction.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Pattern(String);

/// A text that is not a grant pattern.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "invalid tool pattern {value:?}: want <backend>.<name> or <backend>.*, the backend [a-z0-9-]+"
)]
pub struct PatternError {
    /// The rejected input.
    pub value: String,
}

impl Pattern {
    /// `text` if it is a pattern.
    ///
    /// # Errors
    ///
    /// [`PatternError`] when the backend is not `[a-z0-9-]+`, or the name
    /// is not `*` or 1-128 of `A-Z a-z 0-9 _ - .` (MCP's tool names).
    pub fn parse(text: &str) -> Result<Self, PatternError> {
        let ok = text.split_once('.').is_some_and(|(backend, name)| {
            is_backend(backend)
                && (name == "*"
                    || (!name.is_empty()
                        && name.len() <= NAME_MAX
                        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))))
        });
        if ok { Ok(Self(text.to_owned())) } else { Err(PatternError { value: text.to_owned() }) }
    }

    /// The pattern of every tool of `backend`: `<backend>.*`.
    #[must_use]
    pub fn all_of(backend: &str) -> Self {
        Self(format!("{backend}.*"))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The backend: the text before the first `.`.
    #[must_use]
    pub fn backend(&self) -> &str {
        backend_of(&self.0)
    }

    /// True for `<backend>.*`.
    #[must_use]
    pub fn is_backend_wide(&self) -> bool {
        self.0.ends_with(".*")
    }
}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for Pattern {
    type Error = PatternError;

    fn try_from(s: String) -> Result<Self, PatternError> {
        Self::parse(&s)
    }
}

impl From<Pattern> for String {
    fn from(p: Pattern) -> Self {
        p.0
    }
}

impl From<PatternError> for crate::Error {
    fn from(e: PatternError) -> Self {
        Self::Invalid {
            message: e.to_string(),
            hint: Some("for example github.create_issue or github.*".into()),
        }
    }
}

/// True for a backend name: `[a-z0-9-]+`, the prefix of its tools.
#[must_use]
pub fn is_backend(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// The backend of a catalog tool `<backend>.<name>`: the text before the
/// first `.` (a backend name has none). Empty for a name with no `.`, which
/// no backend has.
#[must_use]
pub fn backend_of(tool: &str) -> &str {
    tool.split_once('.').map_or("", |(backend, _)| backend)
}

/// A revoke: `revoked_at`, `revoked_by` and `reason` of a grant row.
/// Its [`Display`](fmt::Display) is `revoked at <time> by <actor>: <reason>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revoke {
    pub at: Timestamp,
    /// The actor: `operator`, `dashboard:<email>`.
    pub by: String,
    pub reason: String,
}

impl fmt::Display for Revoke {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "revoked at {} by {}: {}", utc(self.at), self.by, self.reason)
    }
}

/// One `tool_grants` row of an agent. `granted` is `None` for the row a
/// revoke of one tool under a `<backend>.*` grant inserts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantRow {
    pub pattern: Pattern,
    /// `granted_at`, `granted_by`.
    pub granted: Option<(Timestamp, String)>,
    pub revoked: Option<Revoke>,
}

/// Whether an agent may call a tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantStatus {
    Granted,
    NotGranted,
    Revoked(Revoke),
}

impl GrantStatus {
    /// The status as `search_tools` shows it to `agent` for `tool`
    /// (`core/codemode.md`, "`search_tools` output").
    #[must_use]
    pub fn text(&self, agent: &str, tool: &str) -> String {
        match self {
            Self::Granted => "granted".into(),
            Self::NotGranted => format!(
                "not granted. Ask the operator to grant it: daffy tools grant {agent} {tool}"
            ),
            Self::Revoked(r) => r.to_string(),
        }
    }
}

/// The status of `tool` (`<backend>.<name>`) under one agent's `rows`:
/// the row of the tool itself, else its `<backend>.*` row. No row: not
/// granted. A row with a revoke: revoked. Any other row: granted.
#[must_use]
pub fn status(rows: &[GrantRow], tool: &str) -> GrantStatus {
    let exact = rows.iter().find(|r| r.pattern.as_str() == tool);
    let wide = || {
        rows.iter().find(|r| r.pattern.is_backend_wide() && r.pattern.backend() == backend_of(tool))
    };
    match exact.or_else(wide) {
        None => GrantStatus::NotGranted,
        Some(GrantRow { revoked: Some(r), .. }) => GrantStatus::Revoked(r.clone()),
        Some(_) => GrantStatus::Granted,
    }
}
