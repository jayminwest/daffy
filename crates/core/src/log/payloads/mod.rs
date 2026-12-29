//! Typed event payloads. Each type mirrors the spec file of the module that
//! writes it, and follows the wire rules in [`crate::wire`].

mod agentd;
mod app;
mod children;
mod compaction;
mod files;
mod gateway;
mod hooks;
mod inbox;
mod step;

use std::fmt;

use serde::{Deserialize, Serialize};

pub use crate::tools::{EffectPolicy, FileView, GitInfo};
pub use agentd::{
    AgentPaused, AgentResumed, AgentdStarted, AgentdStopping, AlertCode, AlertRaised,
    DefinitionLoaded, EventsPurged, PauseBy, StopCause,
};
pub use app::{AppCausation, AppEvent};
pub use children::{
    ChildContext, SubagentEnded, SubagentStarted, SubsessionSeeded, SubsessionStarted,
};
pub use compaction::{
    ArchiveAdded, CompactionCompleted, CompactionFailed, CompactionReason, CompactionStarted,
    CompactionTokens, Prefix, StateChanged,
};
pub use files::{ChangeCause, FileChanged, FileHash, FileHashError};
pub use gateway::{CallOutcome, GatewayCallCompleted, GatewayCallStarted};
pub use hooks::{HookPoint, HookVerdict, Verdict};
pub use inbox::{InboxDelivered, InboxItem, TimerCancelled, TimerSet, WakeDecided, WakeVerdict};
pub use step::{
    ModelInput, Outcome, OutputBody, Response, StepCompleted, StepKind, StepOutput, StepPoisoned,
    StepStarted, StopReason, ToolCall, ToolOutput, Usage,
};

/// A model id as the provider names it, for example `anthropic/claude-opus-5.5`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ModelId(pub String);

impl fmt::Display for ModelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
