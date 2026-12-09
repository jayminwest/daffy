//! Gateway call payloads (`core/codemode.md`, "Events"): the journal of the
//! external calls of one `codemode` step. Each event is part of its step
//! (`StepLink::Of(step_id)`) and commits on its own.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use crate::codemode::CallOutcome;
use crate::{Hash, Seq};

/// Event kind `gateway_call_started`: written and committed before agentd
/// sends the call (invariant 1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GatewayCallStarted {
    pub step_id: Seq,
    /// The step's attempt that first sent the call.
    pub attempt: u32,
    /// The call's number in the script: 1, 2, ...
    pub n: u32,
    /// `<backend>.<name>`.
    pub tool: String,
    pub args: Value,
    /// [`crate::codemode::args_hash`] of `args`.
    pub args_hash: Hash,
    /// The script runtime and its version, for example `quickjs-0.9.0/sandbox-1`.
    pub runtime: String,
}

/// Event kind `gateway_call_completed`: written when fleetd's answer
/// arrives, before the script gets it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GatewayCallCompleted {
    pub step_id: Seq,
    pub n: u32,
    pub outcome: CallOutcome,
    /// What the script gets: the tool's result for `ok`, else the
    /// `ToolError` message. Capped at `gateway.max_result` by fleetd.
    pub result: Value,
    pub duration_ms: u64,
}
