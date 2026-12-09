//! The outcome of one gateway call and the `ToolError` text of each
//! failure (`core/codemode.md`, "Call results").

use std::fmt;

use serde::{Deserialize, Serialize};

use super::Revoke;
use crate::Timestamp;
use crate::log::utc;

/// How one gateway call ended: `gateway_call_completed.outcome`,
/// `gateway_calls.outcome`, and the `code` of the script's `ToolError`.
/// Never rename one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallOutcome {
    /// The tool ran; the value is its result.
    Ok,
    /// The tool ran and answered `isError`.
    ToolError,
    NotGranted,
    Revoked,
    /// The catalog lists the tool with a `gone_at`.
    Gone,
    UnknownTool,
    /// The backend failed before the call was sent: it did not run.
    BackendFailed,
    /// The call may have run: fleetd does not know.
    Unknown,
    /// A subsession called a tool that writes: it has gateway reads only
    /// (M7, A19). The backend got nothing.
    Writes,
}

impl CallOutcome {
    /// Every outcome, in the spec's order.
    pub const ALL: [Self; 9] = [
        Self::Ok,
        Self::ToolError,
        Self::NotGranted,
        Self::Revoked,
        Self::Gone,
        Self::UnknownTool,
        Self::BackendFailed,
        Self::Unknown,
        Self::Writes,
    ];

    /// The wire name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::ToolError => "tool_error",
            Self::NotGranted => "not_granted",
            Self::Revoked => "revoked",
            Self::Gone => "gone",
            Self::UnknownTool => "unknown_tool",
            Self::BackendFailed => "backend_failed",
            Self::Unknown => "unknown",
            Self::Writes => "writes",
        }
    }
}

impl fmt::Display for CallOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A call that did not give a result: the script's `ToolError`. Its
/// [`Display`](fmt::Display) is the message, rendered once by whoever
/// decides the outcome and stored, so a replay gives the same text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// The tool's own error text.
    ToolError {
        text: String,
    },
    NotGranted {
        tool: String,
        agent: String,
    },
    Revoked {
        tool: String,
        revoke: Revoke,
    },
    Gone {
        tool: String,
        backend: String,
        since: Timestamp,
    },
    UnknownTool {
        tool: String,
    },
    BackendFailed {
        backend: String,
        error: String,
    },
    /// Call `n` of the script.
    Unknown {
        n: u32,
        tool: String,
    },
    /// A subsession's call of a tool that writes (A19).
    Writes {
        tool: String,
    },
}

impl CallError {
    /// The outcome, the `ToolError`'s `code`.
    #[must_use]
    pub fn outcome(&self) -> CallOutcome {
        match self {
            Self::ToolError { .. } => CallOutcome::ToolError,
            Self::NotGranted { .. } => CallOutcome::NotGranted,
            Self::Revoked { .. } => CallOutcome::Revoked,
            Self::Gone { .. } => CallOutcome::Gone,
            Self::UnknownTool { .. } => CallOutcome::UnknownTool,
            Self::BackendFailed { .. } => CallOutcome::BackendFailed,
            Self::Unknown { .. } => CallOutcome::Unknown,
            Self::Writes { .. } => CallOutcome::Writes,
        }
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ToolError { text } => f.write_str(text),
            Self::NotGranted { tool, agent } => write!(
                f,
                "tool {tool} is not granted to {agent}. Ask the operator: daffy tools grant {agent} {tool}"
            ),
            Self::Revoked { tool, revoke } => write!(f, "tool {tool} was {revoke}"),
            Self::Gone { tool, backend, since } => write!(
                f,
                "tool {tool} is no longer offered by backend {backend} (gone since {}). Use search_tools.",
                utc(*since)
            ),
            Self::UnknownTool { tool } => {
                write!(f, "tool {tool} does not exist. Use search_tools.")
            }
            Self::BackendFailed { backend, error } => write!(
                f,
                "backend {backend} failed before the call was sent: {error}. The call did not run."
            ),
            Self::Unknown { n, tool } => write!(
                f,
                "call {n} ({tool}) was interrupted: outcome unknown. Check before you call it again."
            ),
            Self::Writes { tool } => f.write_str(&crate::children::gateway_write(tool)),
        }
    }
}
