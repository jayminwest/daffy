//! Step payloads (`core/step.md`) and the model response a model step stores
//! (`core/provider.md`, "Events").

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{EffectPolicy, FileView, ModelId};
use crate::definition::Reasoning;
pub use crate::provider::{Response, StopReason, Usage};
use crate::{Hash, Seq};

/// What a step runs: one model call or one tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StepKind {
    /// A model call.
    Model,
    /// A tool call, linked to its `tool_use` block.
    Tool { name: String, call: ToolCall },
}

/// Links a tool step to the `tool_use` block that asked for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The model step whose response holds the `tool_use` block.
    pub model_step: Seq,
    /// The id of that `tool_use` block.
    pub tool_use_id: String,
}

/// Event kind `step_started`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepStarted {
    pub kind: StepKind,
    /// Tool step: the tool input. Model step: a [`ModelInput`].
    pub input: Value,
    pub policy: EffectPolicy,
    /// 1 on the first run; +1 per rerun.
    pub attempt: u32,
}

/// The `input` of a model step's `step_started`. The request itself is not
/// stored; `context::build(head)` makes it again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelInput {
    pub model: ModelId,
    /// How hard the model reasons on this call (`core/context.md`). `None`:
    /// no level, which is every log from before it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Reasoning>,
    pub request_hash: Hash,
    pub bytes: u64,
}

/// How a step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    /// The effect ran and failed.
    Error,
    /// A hook or fleetd refused it; the effect did not run.
    Blocked,
    /// The tool is not permitted; the effect did not run.
    Revoked,
    /// Recovery could not tell whether the effect happened.
    Interrupted,
    /// Crashed agentd too many times; will not run again.
    Poisoned,
}

/// Event kind `step_completed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepCompleted {
    pub outcome: Outcome,
    pub output: StepOutput,
    pub duration_ms: u64,
    /// True if the outcome came from a verify check.
    pub verified: bool,
}

/// The output of a step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StepOutput {
    /// A model step with a response.
    Model(Response),
    /// A tool step.
    Tool(ToolOutput),
    /// A model step with no response (blocked, rejected, retries used up,
    /// poisoned): what went wrong. The tail renders nothing for it.
    Failed { error: String },
}

/// The output of a tool step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// The exact `tool_result` text the model sees, or a blob ref.
    #[serde(flatten)]
    pub body: OutputBody,
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<FileView>,
    /// `Blocked` only: the hook name, or `fleetd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<String>,
}

/// Tool output text, in the event or in `blobs` (`core/log.md`, "Blobs").
///
/// Untagged: serde tries the variants in order, and `Image` has `text` too,
/// so `Image` comes first. A binary without `Image` reads it as `Text`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OutputBody {
    /// The text, stored in the event, and an image whose bytes are in
    /// `blobs` under `image` (rule 9); `size` is the image's length in bytes.
    Image { text: String, image: Hash, media_type: String, size: u64 },
    /// The text, stored in the event.
    Text { text: String },
    /// The text is in `blobs` under `blob`; `size` is its length in bytes.
    Blob { blob: Hash, size: u64 },
}

/// Event kind `step_poisoned`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepPoisoned {
    /// Attempts that ended in a crash.
    pub attempts: u32,
    /// The last error, if one was recorded before the crash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn tool_output_holds_text_or_a_blob_ref_in_its_place() {
        let text = ToolOutput {
            body: OutputBody::Text { text: "ok".into() },
            is_error: false,
            view: None,
            blocked_by: None,
        };
        let v = serde_json::to_value(StepOutput::Tool(text.clone())).unwrap();
        assert_eq!(v, json!({"type": "tool", "text": "ok", "is_error": false}));
        assert_eq!(serde_json::from_value::<StepOutput>(v).unwrap(), StepOutput::Tool(text));

        let blob = ToolOutput {
            body: OutputBody::Blob { blob: Hash::of(b"x"), size: 1 },
            is_error: true,
            view: None,
            blocked_by: Some("fleetd".into()),
        };
        let v = serde_json::to_value(StepOutput::Tool(blob.clone())).unwrap();
        assert_eq!(v["blob"], json!(Hash::of(b"x").as_str()));
        assert!(v.get("text").is_none());
        assert_eq!(serde_json::from_value::<StepOutput>(v).unwrap(), StepOutput::Tool(blob));
    }

    /// `ToolOutput` as a binary without `OutputBody::Image` reads it.
    #[derive(Deserialize)]
    struct Old {
        #[serde(flatten)]
        body: OldBody,
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OldBody {
        Text { text: String },
    }

    #[test]
    fn an_image_output_holds_its_text_and_a_blob_ref_never_base64() {
        let image = ToolOutput {
            body: OutputBody::Image {
                text: "a.png\nimage image/png, 3 bytes".into(),
                image: Hash::of(b"png"),
                media_type: "image/png".into(),
                size: 3,
            },
            is_error: false,
            view: None,
            blocked_by: None,
        };
        let v = serde_json::to_value(StepOutput::Tool(image.clone())).unwrap();
        assert_eq!(
            v,
            json!({
                "type": "tool",
                "text": "a.png\nimage image/png, 3 bytes",
                "image": Hash::of(b"png").as_str(),
                "media_type": "image/png",
                "size": 3,
                "is_error": false,
            })
        );
        assert_eq!(
            serde_json::from_value::<StepOutput>(v.clone()).unwrap(),
            StepOutput::Tool(image)
        );

        // A binary without the image variant reads the text alone.
        let OldBody::Text { text } = serde_json::from_value::<Old>(v).unwrap().body;
        assert_eq!(text, "a.png\nimage image/png, 3 bytes");
    }
}
