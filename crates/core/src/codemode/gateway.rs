//! The gateway's wire (`fleetd/gateway.md`, "Call", "Search"): agentd's
//! requests to fleetd and fleetd's answers. A refusal is the model proxy's
//! 403 form ([`crate::proxy::Refusal`], codes `kill_switch`,
//! `agent_stopped`, `not_logged`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{CallError, CallOutcome, GrantStatus, args_hash};
use crate::log::payloads::GatewayCallCompleted;
use crate::{Hash, Seq};

pub use crate::proxy::{ATTEMPT, REFUSED, STEP};

/// The call route.
pub const CALL_PATH: &str = "/v1/tools/call";
/// The search route.
pub const SEARCH_PATH: &str = "/v1/tools/search";
/// The request header with the call's `n`. [`STEP`] and [`ATTEMPT`] name
/// its step and attempt.
pub const CALL: &str = "x-daffy-call";

/// The body of `POST /v1/tools/call`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Call {
    /// `<backend>.<name>`.
    pub tool: String,
    pub args: Value,
}

impl Call {
    /// The hash that `gateway_call_started` and `gateway_calls` hold.
    #[must_use]
    pub fn args_hash(&self) -> Hash {
        args_hash(&self.args)
    }
}

/// fleetd's 200 answer to a call: what the script gets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub outcome: CallOutcome,
    /// `ok`: the tool's result (its JSON, else its text). Any other
    /// outcome: the `ToolError` message, a string.
    pub value: Value,
}

impl Answer {
    /// A result.
    #[must_use]
    pub fn ok(value: Value) -> Self {
        Self { outcome: CallOutcome::Ok, value }
    }

    /// A failure, its message rendered now.
    #[must_use]
    pub fn failed(error: &CallError) -> Self {
        Self { outcome: error.outcome(), value: Value::String(error.to_string()) }
    }

    /// The `gateway_call_completed` of call `n` of step `step_id` that
    /// logs this answer.
    #[must_use]
    pub fn completed(self, step_id: Seq, n: u32, duration_ms: u64) -> GatewayCallCompleted {
        GatewayCallCompleted { step_id, n, outcome: self.outcome, result: self.value, duration_ms }
    }
}

impl From<&GatewayCallCompleted> for Answer {
    /// The logged answer of a completed call, for a replay.
    fn from(c: &GatewayCallCompleted) -> Self {
        Self { outcome: c.outcome, value: c.result.clone() }
    }
}

/// The query of `GET /v1/tools/search` (`?q=<query>&limit=<n>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Search {
    pub q: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

impl Search {
    /// Hits when the model gives no `limit`.
    pub const DEFAULT_LIMIT: u32 = 8;
    /// The most hits one search returns.
    pub const MAX_LIMIT: u32 = 50;

    /// The number of hits to return: `limit` within 1-50, else 8.
    #[must_use]
    pub fn limit(&self) -> u32 {
        self.limit.map_or(Self::DEFAULT_LIMIT, |n| n.clamp(1, Self::MAX_LIMIT))
    }
}

/// fleetd's 200 answer to a search: the `search_tools` output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub text: String,
}

/// One catalog entry that matches a search, with its status for the
/// caller.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub tool: String,
    pub description: String,
    pub input_schema: Value,
    pub status: GrantStatus,
    /// Granted, but the tool writes and the caller has gateway reads only
    /// (`fleetd/gateway.md`, check 8): a call answers `writes`.
    pub writes: bool,
}

/// The status of a granted tool that writes, for a caller with gateway
/// reads only (a subsession, a procedure's `agent()` call).
pub const WRITES: &str = "writes: granted, but you have gateway reads only";

/// The `search_tools` output for `agent` (`core/codemode.md`,
/// "`search_tools` output"): per hit, `<tool>: <status>`, then its
/// description and its input schema, indented. No hit names the query and
/// the `backends`.
#[must_use]
pub fn render(agent: &str, query: &str, hits: &[Hit], backends: &[String]) -> String {
    if hits.is_empty() {
        let names = if backends.is_empty() { "none".into() } else { backends.join(", ") };
        return format!("no tools match \"{query}\". Backends: {names}.");
    }
    let mut out = Vec::new();
    for hit in hits {
        let status = if hit.writes { WRITES.to_owned() } else { hit.status.text(agent, &hit.tool) };
        out.push(format!("{}: {status}", hit.tool));
        out.extend(
            hit.description.lines().filter(|l| !l.trim().is_empty()).map(|l| format!("  {l}")),
        );
        out.push(format!("  input: {}", hit.input_schema));
    }
    out.join("\n")
}
