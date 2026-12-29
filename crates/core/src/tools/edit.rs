//! `edit`: replace the one occurrence of `old` with `new`. Policy: Verify.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    EffectPolicy, Output, StepCtx, Tool, ToolDef, ToolError, ToolUser, VerifyResult, parse,
};

/// The `edit` tool. Policy: Verify.
#[derive(Debug, Default, Clone, Copy)]
pub struct Edit {
    user: ToolUser,
}

impl Edit {
    /// `edit` whose file IO runs as `user`.
    #[must_use]
    pub fn new(user: ToolUser) -> Self {
        Self { user }
    }
}

#[derive(Deserialize)]
struct Input {
    path: String,
    old: String,
    new: String,
}

impl Tool for Edit {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "edit".into(),
            description: "Replace text in a file. `old` must occur exactly once in the file. \
                          Read the file first."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "The file to change."},
                    "old": {"type": "string", "description": "The exact text to replace. It must occur once."},
                    "new": {"type": "string", "description": "The text to put in its place."}
                },
                "required": ["path", "old", "new"],
                "additionalProperties": false
            }),
            policy: EffectPolicy::Verify,
            background: false,
        }
    }

    fn alone(&self) -> bool {
        true
    }

    fn run(&self, input: &Value, ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        let input: Input = parse(input)?;
        let path = self.user.resolve(ctx.workdir, &input.path);
        let shown = path.display();
        if input.old.is_empty() {
            return Err(ToolError(format!("old is empty. Give the text in {shown} to replace.")));
        }
        ctx.files.guard(&path, None).map_err(ToolError)?;
        self.user.edit(&path, input.old, input.new, ctx.step_id, ctx.attempt)?;
        let view = ctx.files.view(&path, ctx.step_id).map_err(ToolError)?;
        Ok(Output { text: format!("edited {shown}"), view: Some(view), image: None })
    }

    /// `new` present and `old` absent → `Happened`. `old` present →
    /// `NotHappened`. Neither → `CannotTell`. When `new` contains `old`, `old`
    /// stays present after the edit, so `new` present → `CannotTell`.
    fn verify(&self, input: &Value, ctx: &StepCtx<'_>) -> VerifyResult {
        let Ok(input) = parse::<Input>(input) else { return VerifyResult::CannotTell };
        let path = self.user.resolve(ctx.workdir, &input.path);
        let Ok(text) = self.user.read_text(&path) else { return VerifyResult::CannotTell };
        let has_old = !input.old.is_empty() && text.contains(&input.old);
        let has_new = text.contains(&input.new);
        if has_new && input.new.contains(&input.old) {
            return VerifyResult::CannotTell;
        }
        if has_old {
            return VerifyResult::NotHappened;
        }
        if !has_new {
            return VerifyResult::CannotTell;
        }
        match ctx.files.view(&path, ctx.step_id) {
            Ok(view) => VerifyResult::Happened(Output {
                text: format!("edited {}", path.display()),
                view: Some(view),
                image: None,
            }),
            Err(_) => VerifyResult::CannotTell,
        }
    }
}
