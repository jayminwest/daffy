//! Child payloads (`core/children.md`, "Events"): the starts and ends of
//! subsessions and subagents in the parent's log, and the seed that opens a
//! subsession's own log.

use serde::{Deserialize, Serialize};

use super::ModelId;
use crate::{Hash, Seq};

/// Where a subsession's context starts (A8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildContext {
    /// The parent's last request, then the role block.
    Fork,
    /// The parent's tools array, an identity from its definition, then the
    /// role block.
    Fresh,
}

/// Event kind `subsession_started`, in the parent's log, part of the spawn
/// step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubsessionStarted {
    /// The spawn step: the subsession's id.
    pub step_id: Seq,
    pub context: ChildContext,
    pub model: ModelId,
    /// The subsession's `tools.enabled`.
    pub tools: Vec<String>,
    /// The subsession's `tools.workdir` when it has its own worktree (A12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// The systemd unit, `daffy-sub-[<name>-]<step_id>`.
    pub unit: String,
}

/// Event kind `subsession_seeded`: the first event of a subsession's log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubsessionSeeded {
    /// The parent's path (`core/children.md`, "Attribution").
    pub parent: String,
    pub step_id: Seq,
    pub task: String,
    /// The blob of the request prefix the subsession starts from
    /// (`children::Seed::blob`).
    pub prefix: Hash,
}

/// Event kind `subagent_started`, in the parent's log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentStarted {
    /// `<name>` of `<agent>/<name>`.
    pub name: String,
    /// The definition version saved in fleetd.
    pub definition: String,
}

/// Event kind `subagent_ended`, in the parent's log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentEnded {
    pub name: String,
    pub reason: String,
}
