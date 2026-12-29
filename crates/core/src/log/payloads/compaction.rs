//! Compaction payloads (`core/compaction.md`) and the state payloads it
//! depends on (`core/state.md`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ChangeCause, ModelId};
use crate::definition::Reasoning;
use crate::plugin::PluginRun;
use crate::{Hash, Seq, Timestamp};

/// Why a compaction runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionReason {
    /// `agentd init`: the first prefix. No fork.
    Init,
    /// `context::size() >= compaction.compact_at`.
    Threshold,
    /// The loop goes idle with a large tail.
    Idle,
    /// The definition changed model, thinking, reasoning or `cache_ttl`.
    ModelSwitch,
    /// `daffy compact`, or the dashboard.
    Operator,
    /// `daffy compact --emergency`. No fork.
    Emergency,
}

/// Event kind `compaction_started`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionStarted {
    pub reason: CompactionReason,
    pub old_head: Seq,
    /// The model of the fork: the model at `old_head`.
    pub model: ModelId,
}

/// Event kind `compaction_completed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionCompleted {
    /// The `compaction_started` event.
    pub started: Seq,
    pub new_head: Seq,
    pub prefix: Prefix,
    /// The last `state_changed` at completion.
    pub state_version: Seq,
    pub handoff: String,
    pub fork_steps: u32,
    /// `context::size()` of the old context and of the new one. `None`
    /// for a compaction with no fork, and in a log from before it was
    /// recorded. An optional field of v1: a binary that predates it reads
    /// the payload and ignores the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<CompactionTokens>,
}

/// The tokens a compaction found and left (`fleetd/dashboard.md`,
/// "Context page": the head's before -> after).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionTokens {
    /// `context::size()` of the context at `old_head` when the fork ended:
    /// the fork's own steps do not count.
    pub before: u64,
    /// `after_compaction()`: the size of the request the new head builds.
    pub after: u64,
}

/// The fixed part of every request until the next compaction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Prefix {
    /// The definition version it was rendered from.
    pub definition: String,
    pub model: ModelId,
    /// `provider.upstream` of that definition: the upstream `model` ran on.
    /// The fork of a model switch pins it (R17). `None` in a log from
    /// before it was recorded, and in a subsession's seed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Value>,
    /// How hard the model reasons on the requests from this prefix. `None`:
    /// no level, which is every log from before it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Reasoning>,
    pub cache_ttl: String,
    /// Rendered identity text.
    pub identity: String,
    /// The tools array, canonical JSON.
    pub tools: String,
    /// The context function's system blocks (`core/context.md`, "Context
    /// function"). `None`: the default blocks, from `identity`, the
    /// state snapshot and the handoff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<Vec<String>>,
    /// The context function's run, also on its fallback (`core/harness.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<PluginRun>,
}

/// Event kind `compaction_failed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionFailed {
    pub started: Seq,
    pub error: String,
}

/// Event kind `state_changed` (`core/state.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateChanged {
    /// sha256 of the content.
    pub hash: Hash,
    /// The full content; `None` if an earlier `state_changed` has this hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub cause: ChangeCause,
}

/// Event kind `archive_added` (`core/state.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchiveAdded {
    pub text: String,
    /// When the fact was true or happened; set by the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<Timestamp>,
    /// The `state_changed` event the item came from.
    pub from_version: Seq,
}
