//! Hook verdict payload (`core/hooks.md`).

use serde::{Deserialize, Serialize};

use crate::Hash;
use crate::plugin::PluginRun;

/// Where agentd calls a hook: the definition's type, one type for both.
pub use crate::definition::HookPoint;

/// A gate hook's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Allow,
    Block,
    Replace,
    Wake,
    Defer,
    Drop,
    Continue,
}

/// Event kind `hook_verdict`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookVerdict {
    pub point: HookPoint,
    /// The hook's name.
    pub hook: String,
    pub verdict: Verdict,
    pub reason: String,
    /// Set if the verdict came from `on_error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub duration_ms: u64,
    /// sha256 of the output before a `replace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_hash: Option<Hash>,
    /// A JS hook's run (`core/harness.md`, "Plug-in run"); `None` for a
    /// `cmd` hook. An optional field of v1: a binary that predates it
    /// reads the payload and ignores the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js: Option<PluginRun>,
}
