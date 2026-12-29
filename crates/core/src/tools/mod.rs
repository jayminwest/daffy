//! Tools (`core/tools.md`): each tool's definition, the tools array, the
//! permit check and the input check. Offer is the tools array: every tool in
//! the [`Registry`]. Permit is [`Registry::permit`], from `tools.enabled`.
//! Reach is the VM, not this module.
//!
//! The built-in tools `read`, `write`, `edit` and `bash` live here. `bash` is
//! the one place in the core that runs a process: the spec puts it here.

mod bash;
mod disk;
mod edit;
pub mod files;
mod identity;
pub mod image;
mod permit;
mod read;
mod registry;
pub(crate) mod schema;
pub mod tool_env;
mod write;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Clock, Seq};

pub use bash::Bash;
pub use disk::{Seen, Stat};
pub use edit::Edit;
pub use files::{FileView, Files, GitInfo, PlainFiles};
pub use identity::{IO_COMMAND, ToolUser, serve_io};
pub use permit::{Enabled, FORK_TOOLS};
pub use read::Read;
pub use registry::{Refusal, Registry};
pub use write::Write;

/// What recovery does with an in-flight step (`core/step.md`). Fixed per
/// tool in the binary (O9): neither the model nor the definition changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectPolicy {
    /// Safe to run again.
    Rerun,
    /// Ask the world whether it happened, then decide.
    Verify,
    /// Tell the model it was interrupted; never run again.
    Surface,
}

/// One tool's definition.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDef {
    /// Unique; `[a-z_]+`.
    pub name: String,
    /// Shown to the model.
    pub description: String,
    /// A JSON Schema, checked before the effect (`Registry::validate`).
    pub input_schema: Value,
    /// Fixed per tool (O9).
    pub policy: EffectPolicy,
    /// The model may ask to run it in the background (M3).
    pub background: bool,
}

/// The result of a `verify` check (Verify policy only).
#[derive(Debug, Clone, PartialEq)]
pub enum VerifyResult {
    /// The effect happened; this is its output.
    Happened(Output),
    /// The effect did not happen: safe to run again.
    NotHappened,
    /// The world cannot tell: the step is `Interrupted`.
    CannotTell,
}

/// A tool's successful output.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    /// The tool's full result text. The step runner caps it with
    /// `log::Outputs::cap_step` before the model sees it or the log stores it.
    pub text: String,
    /// The file view of a `read`, `write` or `edit` (`agentd/files.md`).
    pub view: Option<FileView>,
    /// The image of a `read` of an image file (`core/tools.md`, "`read` of
    /// an image"): the model sees it after `text`. The log stores its bytes
    /// as a blob (`core/log.md`, "Blobs", rule 9).
    pub image: Option<Image>,
}

impl Output {
    /// Plain text output with no file view.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self { text: text.into(), view: None, image: None }
    }
}

/// An image a tool gives the model: its media type and its bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    /// `image/png`, `image/jpeg`, `image/gif` or `image/webp`.
    pub media_type: String,
    /// The file's bytes, raw (not base64).
    pub bytes: Vec<u8>,
}

/// The effect ran and failed. The step completes as `Error` with this text,
/// which names the fix.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ToolError(pub String);

/// How an effect that gave no output ended ([`Tool::effect`]): the step's
/// outcome. Only `codemode` ends other than [`Ended::Failed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// The effect ran and failed: `Error`.
    Failed(ToolError),
    /// The effect cannot go on, and what it did is in the log: `Interrupted`
    /// with this text.
    Interrupted(String),
    /// fleetd refused a call of the effect (`core/step.md`, "Calls to
    /// fleetd"): `Blocked` by `fleetd` with `text`, and the agent pauses by
    /// `Fleetd` with fleetd's `reason`.
    Refused { text: String, reason: String },
}

impl Ended {
    /// The text the model sees.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::Failed(e) => &e.0,
            Self::Interrupted(text) | Self::Refused { text, .. } => text,
        }
    }
}

impl From<ToolError> for Ended {
    fn from(e: ToolError) -> Self {
        Self::Failed(e)
    }
}

/// Everything a tool can reach in agentd. A tool has no other access.
pub struct StepCtx<'a> {
    /// The step's id.
    pub step_id: Seq,
    /// 1 on the first run; +1 per rerun.
    pub attempt: u32,
    /// `tools.workdir`: the working directory and base for relative paths.
    pub workdir: &'a Path,
    /// Tests use a fake clock.
    pub clock: &'a dyn Clock,
    /// View and guard (`agentd/files.md`).
    pub files: &'a dyn Files,
}

impl StepCtx<'_> {
    /// `path` as the tool uses it: a relative path resolves against
    /// `tools.workdir`; an absolute path stays as it is. A tool that takes a
    /// file path resolves it with [`ToolUser::resolve`], which also expands a
    /// leading `~`.
    #[must_use]
    pub fn resolve(&self, path: &str) -> PathBuf {
        self.workdir.join(path)
    }
}

/// One tool. Implementations must be deterministic in [`Tool::def`].
pub trait Tool: Send + Sync {
    /// The definition. The same value every time in one binary.
    fn def(&self) -> ToolDef;

    /// Runs the effect. `input` has passed [`Registry::validate`].
    ///
    /// # Errors
    ///
    /// [`ToolError`] when the effect ran and failed.
    fn run(&self, input: &Value, ctx: &StepCtx<'_>) -> Result<Output, ToolError>;

    /// Runs the effect of a step: [`Tool::run`], unless the tool may end
    /// its step other than `Ok` or `Error` ([`Ended`]).
    ///
    /// # Errors
    ///
    /// How the effect ended when it gave no output.
    fn effect(&self, input: &Value, ctx: &StepCtx<'_>) -> Result<Output, Ended> {
        self.run(input, ctx).map_err(Ended::Failed)
    }

    /// The policy of a call with `input`: the def's, except where the input
    /// changes the effect (a `bash` background start is `Verify`).
    fn policy(&self, _input: &Value) -> EffectPolicy {
        self.def().policy
    }

    /// The effect runs alone in its turn (`core/step.md`, `run_parallel`):
    /// the calls before it end before it starts, the calls after it start
    /// after it ends. `write` and `edit`, whose temp file sits in the tree
    /// that another call (`bash`, `grep`) may read.
    fn alone(&self) -> bool {
        false
    }

    /// Asks the world whether an interrupted run happened. Only tools with
    /// the Verify policy override it.
    fn verify(&self, _input: &Value, _ctx: &StepCtx<'_>) -> VerifyResult {
        VerifyResult::CannotTell
    }
}

/// Parses validated input into a tool's typed input.
fn parse<T: serde::de::DeserializeOwned>(input: &Value) -> Result<T, ToolError> {
    T::deserialize(input).map_err(|e| ToolError(format!("input: {e}")))
}

#[cfg(test)]
mod tests;
