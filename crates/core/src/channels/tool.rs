//! The `send` tool (`core/channels.md`, "send tool"): one tool for every
//! channel. Its effect and its verify check are the [`Router`]'s.

use std::path::PathBuf;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Address, Router, SentId, VerifyResult};
use crate::tools::{self, EffectPolicy, Output, Registry, StepCtx, Tool, ToolDef, ToolError};

/// `send`. Policy: Verify, through the adapter's `verify`.
pub struct SendTool(pub Arc<Router>);

/// Adds `send` over `router`.
///
/// # Errors
///
/// As [`Registry::add`]: a tool of the same name is already there.
pub fn add_tool(registry: &mut Registry, router: &Arc<Router>) -> crate::Result<()> {
    registry.add(Box::new(SendTool(router.clone())))
}

/// The description of `files` in the input schema.
const FILES: &str = "Files on this VM to attach, for example screenshots (png, jpeg, gif, webp): \
                     at most 10, each at most 20 MB. A relative path is in tools.workdir. A \
                     channel that takes no files gives an error.";

#[derive(Deserialize)]
struct Input {
    to: String,
    text: String,
    /// Paths of files to attach; a relative path resolves against
    /// `tools.workdir`.
    #[serde(default)]
    files: Vec<String>,
}

fn input(v: &Value) -> Result<Input, ToolError> {
    Input::deserialize(v).map_err(|e| ToolError(format!("input: {e}")))
}

/// The output text: `sent to <resolved address> as <sent_id>`.
fn sent(to: &Address, id: &SentId) -> Output {
    Output::text(format!("sent to {to} as {}", id.0))
}

impl Tool for SendTool {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "send".into(),
            description: "Send a message. `to` is an address: `operator`, a source of an item \
                          you got (a reply goes to its thread), or an address in \
                          channels.send_to. Forms: <family>, <family>:<detail>, \
                          <family>:<detail>/<thread>."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "to": {"type": "string", "description": "Where the message goes, for example operator or slack:#daffy/1712.33."},
                    "text": {"type": "string", "description": "The message."},
                    "files": {"type": "array", "items": {"type": "string"}, "description": FILES}
                },
                "required": ["to", "text"],
                "additionalProperties": false
            }),
            policy: EffectPolicy::Verify,
            background: false,
        }
    }

    fn run(&self, input_value: &Value, ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        let i = input(input_value)?;
        let files: Vec<PathBuf> = i.files.iter().map(|f| ctx.resolve(f)).collect();
        let (to, id) = self
            .0
            .send_files(&i.to, &i.text, &files, ctx.step_id)
            .map_err(|e| ToolError(e.to_string()))?;
        Ok(sent(&to, &id))
    }

    /// A target that no longer resolves cannot tell: recovery surfaces it.
    fn verify(&self, input_value: &Value, ctx: &StepCtx<'_>) -> tools::VerifyResult {
        let Ok(i) = input(input_value) else { return tools::VerifyResult::CannotTell };
        match self.0.verify(&i.to, ctx.step_id) {
            Ok((to, VerifyResult::Happened(id))) => tools::VerifyResult::Happened(sent(&to, &id)),
            Ok((_, VerifyResult::NotHappened)) => tools::VerifyResult::NotHappened,
            Ok((_, VerifyResult::CannotTell)) | Err(_) => tools::VerifyResult::CannotTell,
        }
    }
}
