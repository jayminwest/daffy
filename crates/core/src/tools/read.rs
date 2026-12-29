//! `read`: the file view header, then the lines as `cat -n` gives them. An
//! image file gives the header, an image line and the image
//! (`core/tools.md`, "`read` of an image").

use std::fmt::Write as _;
use std::fs::FileType;
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use nix::fcntl::OFlag;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    EffectPolicy, Image, Output, StepCtx, Tool, ToolDef, ToolError, ToolUser, image, parse,
};

/// The `read` tool. Policy: Rerun.
#[derive(Debug, Default, Clone, Copy)]
pub struct Read {
    user: ToolUser,
}

impl Read {
    /// `read` whose file IO runs as `user`.
    #[must_use]
    pub fn new(user: ToolUser) -> Self {
        Self { user }
    }
}

#[derive(Deserialize)]
struct Input {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

impl Tool for Read {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "read".into(),
            description: "Read a text file. The output starts with a header line (path, \
                          modified time, git), then each line with its number, as cat -n \
                          gives it. A relative path resolves against the working directory."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "The file to read."},
                    "offset": {"type": "integer", "minimum": 1, "description": "The first line number. Default 1."},
                    "limit": {"type": "integer", "minimum": 1, "description": "The number of lines. Default: to the end."}
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            policy: EffectPolicy::Rerun,
            background: false,
        }
    }

    fn run(&self, input: &Value, ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        let input: Input = parse(input)?;
        let path = self.user.resolve(ctx.workdir, &input.path);
        let shown = path.display();
        let text = match self.user.read_file(&path)? {
            Content::Text(text) => text,
            Content::Image(img) => return image_output(&path, img, ctx),
        };
        let view = ctx.files.view(&path, ctx.step_id).map_err(ToolError)?;
        let total = text.lines().count();
        let first = input.offset.unwrap_or(1);
        if first > total.max(1) {
            return Err(ToolError(format!(
                "offset {first} is past the end of {shown} ({total} lines). Give an offset from 1 to {}.",
                total.max(1)
            )));
        }
        let mut out = ctx.files.header(&view);
        let lines =
            text.lines().enumerate().skip(first - 1).take(input.limit.unwrap_or(usize::MAX));
        for (i, line) in lines {
            let _ = write!(out, "\n{:>6}\t{line}", i + 1);
        }
        Ok(Output { text: out, view: Some(view), image: None })
    }
}

/// The output of a `read` of an image: the header line, the image line and
/// the image.
fn image_output(path: &Path, img: Image, ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
    let view = ctx.files.view(path, ctx.step_id).map_err(ToolError)?;
    let size = u64::try_from(img.bytes.len()).unwrap_or(u64::MAX);
    let dims = image::dimensions(&img.media_type, &img.bytes);
    let mut out = ctx.files.header(&view);
    let _ = write!(out, "\n{}", image::line(&img.media_type, size, dims));
    Ok(Output { text: out, view: Some(view), image: Some(img) })
}

/// What [`read_file`] found: the text of a text file, or an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Content {
    Text(String),
    Image(Image),
}

/// The text of the regular file at `path`. A file that is not a regular
/// file, or that is binary (an image too), gives `<path> is not a text file
/// (<kind>)`.
pub(super) fn read_text(path: &Path) -> Result<String, ToolError> {
    match read_file(path, false)? {
        Content::Text(text) => Ok(text),
        Content::Image(_) => {
            Err(ToolError(format!("{} is not a text file (binary)", path.display())))
        }
    }
}

/// The content of the regular file at `path`. With `images`, a file whose
/// magic bytes are an image's ([`image::media_type`]) is an image, within
/// the caps of [`image::check`]; the byte cap is checked before the file is
/// read whole. Else as [`read_text`].
pub(super) fn read_file(path: &Path, images: bool) -> Result<Content, ToolError> {
    let shown = path.display();
    let io = |e: std::io::Error| ToolError(io_text(&shown, &e));
    // Non-blocking open, then fstat: a FIFO never blocks agentd.
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(OFlag::O_NONBLOCK.bits())
        .open(path)
        .map_err(io)?;
    let meta = file.metadata().map_err(io)?;
    if let Some(kind) = not_regular(meta.file_type()) {
        return Err(ToolError(format!("{shown} is not a text file ({kind})")));
    }
    let mut bytes = Vec::new();
    file.by_ref().take(image::SNIFF_BYTES).read_to_end(&mut bytes).map_err(io)?;
    let media = if images { image::media_type(&bytes) } else { None };
    if media.is_some() {
        image::check(&shown, meta.len(), None)?;
    }
    file.read_to_end(&mut bytes).map_err(io)?;
    if let Some(media_type) = media {
        // The file can grow between the stat and the read.
        let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        image::check(&shown, size, image::dimensions(media_type, &bytes))?;
        return Ok(Content::Image(Image { media_type: media_type.to_owned(), bytes }));
    }
    if bytes.contains(&0) {
        return Err(ToolError(format!("{shown} is not a text file (binary)")));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| ToolError(format!("{shown} is not a text file (binary)")))?;
    Ok(Content::Text(text))
}
/// The kind of a file that is not a regular file. `open` follows symlinks,
/// so a symlink to a regular file reads.
fn not_regular(t: FileType) -> Option<&'static str> {
    use std::os::unix::fs::FileTypeExt as _;
    if t.is_file() {
        None
    } else if t.is_dir() {
        Some("directory")
    } else if t.is_fifo() {
        Some("fifo")
    } else if t.is_socket() {
        Some("socket")
    } else if t.is_block_device() || t.is_char_device() {
        Some("device")
    } else {
        Some("unknown kind")
    }
}

/// An IO error as text that names the fix.
pub(super) fn io_text(path: &std::path::Display<'_>, e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => {
            format!(
                "{path} does not exist. Check the path; a relative path starts at the working directory."
            )
        }
        std::io::ErrorKind::PermissionDenied => format!("permission denied for {path}."),
        _ => format!("cannot use {path}: {e}"),
    }
}
