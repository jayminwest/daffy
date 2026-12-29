//! Payloads agentd writes for itself: start, stop, definition, pause, alerts
//! (`agentd/startup.md`, `agentd/loop.md`, `core/log.md`).

use serde::{Deserialize, Serialize};

use crate::Seq;

/// Event kind `agentd_started`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentdStarted {
    /// Version and git commit.
    pub binary: String,
    /// Definition version.
    pub definition: String,
    /// Time since the last event before this start.
    pub down_ms: u64,
    /// Steps that `recover()` completed.
    pub in_flight: u32,
    /// Steps that `recover()` poisoned.
    pub poisoned: u32,
}

/// Why agentd stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopCause {
    Update,
    Operator,
    Fatal,
}

/// Event kind `agentd_stopping`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentdStopping {
    pub reason: StopCause,
}

/// Event kind `definition_loaded`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefinitionLoaded {
    /// Definition version (glossary).
    pub version: String,
    /// The full definition text.
    pub text: String,
}

/// Who paused or resumed the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseBy {
    Operator,
    Fleetd,
    Agentd,
    /// The cascade of a pause of the parent to a subagent (`core/children.md`, A13).
    Parent,
}

/// Event kind `agent_paused`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPaused {
    pub by: PauseBy,
    pub reason: String,
}

/// Event kind `agent_resumed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentResumed {
    pub by: PauseBy,
}

/// The fault an alert reports (`core/log.md`, "Alerts").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertCode {
    Poisoned,
    Paused,
    CompactionFailed,
    StateOverCap,
    CompactionIneffective,
    DefinitionInvalid,
    DefinitionOverwritten,
    IdleContinueCap,
    ChannelDown,
    DiskLow,
    FleetdUnreachable,
    UpstreamDown,
    ReplicationLag,
    ReplicationRejected,
    UnsentReply,
    ModelRefused,
    MaxTokensCuts,
    ContextPluginFailed,
}

/// Event kind `alert_raised`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertRaised {
    pub code: AlertCode,
    pub text: String,
}

/// Event kind `events_purged` (M3). Never holds the purged text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventsPurged {
    pub seqs: Vec<Seq>,
    pub reason: String,
}
