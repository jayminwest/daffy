//! `write`: guard, then a temp file in the same directory, then a rename. A
//! kill at any point leaves the old content or the new content, never a mix.

use std::io::Write as _;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use super::read::io_text;
use super::{EffectPolicy, Output, StepCtx, Tool, ToolDef, ToolError, ToolUser, parse};
use crate::Seq;

/// The `write` tool. Policy: Rerun.
#[derive(Debug, Default, Clone, Copy)]
pub struct Write {
    user: ToolUser,
}

impl Write {
    /// `write` whose file IO runs as `user`.
    #[must_use]
    pub fn new(user: ToolUser) -> Self {
        Self { user }
    }
}

#[derive(Deserialize)]
struct Input {
    path: String,
    content: String,
}

impl Tool for Write {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "write".into(),
            description: "Write a file: replace its content, or create it and its parent \
                          directories. To change an existing file, read it first."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "The file to write."},
                    "content": {"type": "string", "description": "The full new content."}
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
            policy: EffectPolicy::Rerun,
            background: false,
        }
    }

    fn alone(&self) -> bool {
        true
    }

    fn run(&self, input: &Value, ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        let input: Input = parse(input)?;
        let path = self.user.resolve(ctx.workdir, &input.path);
        ctx.files.guard(&path, Some(input.content.as_bytes())).map_err(ToolError)?;
        let len = input.content.len();
        self.user.replace(&path, input.content, ctx.step_id, ctx.attempt)?;
        let view = ctx.files.view(&path, ctx.step_id).map_err(ToolError)?;
        let text = format!("wrote {len} bytes to {}", path.display());
        Ok(Output { text, view: Some(view), image: None })
    }
}

/// Replaces the content of `path` with `bytes`: a temp file in the same
/// directory, synced, then renamed over `path`. Creates parent directories
/// and keeps the permissions of an existing file. A symlink is written
/// through: the target changes, as the guard and the view see it, and the
/// link stays. The temp name has the step's id and attempt.
pub(super) fn replace(
    path: &Path,
    bytes: &[u8],
    step_id: Seq,
    attempt: u32,
) -> Result<(), ToolError> {
    let shown = path.display();
    let io = |e: std::io::Error| ToolError(io_text(&shown, &e));
    let target;
    let path = if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        target = path.canonicalize().map_err(io)?;
        target.as_path()
    } else {
        path
    };
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(ToolError(format!("{shown} is not a file path. Give a path to a file.")));
    };
    std::fs::create_dir_all(dir).map_err(io)?;
    let tmp = dir.join(format!(".{}.daffy-{step_id}-{attempt}.tmp", name.to_string_lossy()));
    let perms = std::fs::metadata(path).ok().map(|m| m.permissions());
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        if let Some(perms) = perms {
            f.set_permissions(perms)?;
        }
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(io)
}
