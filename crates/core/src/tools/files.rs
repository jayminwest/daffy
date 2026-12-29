//! The [`Files`] trait: what `read`, `write`, `edit` and the step runner need
//! from the file tracker (`agentd/files.md`). agentd gives the real tracker
//! (`agentd::files::Tracker`); [`PlainFiles`] is a pass-through with no guard
//! and no tracking, for tests and tools that run without a tracker.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::log::payloads::FileHash;
use crate::log::{self, Tx};
use crate::{Hash, Seq};

/// One sight of a file's content by the model (`agentd/files.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileView {
    /// Absolute, symlinks resolved.
    pub path: PathBuf,
    /// sha256 of the bytes after the step; `size:<n>:mtime:<ns>` for a file
    /// over `files.max_hash_bytes`.
    pub hash: FileHash,
    /// Size in bytes.
    pub size: u64,
    /// Modification time, unix ns.
    pub mtime: i64,
    /// Set if the file is in a git work tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitInfo>,
}

/// Where a viewed file sits in git.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitInfo {
    /// HEAD commit of the work tree.
    pub commit: String,
    /// The file differs from HEAD.
    pub dirty: bool,
}

/// View, guard and observe. Implemented by agentd's file tracker.
pub trait Files: Send + Sync {
    /// Called by `read`, `write` and `edit` after the effect: the view for
    /// the step output.
    ///
    /// # Errors
    ///
    /// A text for the model when the file cannot be read.
    fn view(&self, path: &Path, step_id: Seq) -> Result<FileView, String>;

    /// The header line that starts a `read` output (`agentd/files.md`,
    /// "What the model sees").
    fn header(&self, view: &FileView) -> String;

    /// Called by `write` (with its `content`) and `edit` (with `None`)
    /// before the effect. It refuses two things (`agentd/files.md`, "guard"):
    /// a file that changed since the model's last view of it, and a file the
    /// model never read in this context. `files.require_view` says which of
    /// the two a definition keeps.
    ///
    /// # Errors
    ///
    /// The guard text, which names the fix. The effect must not run.
    fn guard(&self, path: &Path, content: Option<&[u8]>) -> Result<(), String>;

    /// Called by the step runner after each tool step, in the transaction
    /// that appends its `step_completed`, before that append (`core/step.md`,
    /// `run` step 6). Appends `file_changed{Step}` for each tracked file that
    /// the step changed without a view, and `state_changed{Step}` for a new
    /// `state.path` content. `view` is the step's own file view, if any.
    ///
    /// # Errors
    ///
    /// A log failure; the caller's transaction then writes nothing.
    fn observe(&self, tx: &mut Tx<'_>, step_id: Seq, view: Option<&FileView>) -> log::Result<()>;
}

/// A [`Files`] with no tracking: no guard, no git, a header of the path only.
#[derive(Debug, Default, Clone, Copy)]
pub struct PlainFiles;

impl Files for PlainFiles {
    fn view(&self, path: &Path, _step_id: Seq) -> Result<FileView, String> {
        let fail = |e: std::io::Error| format!("cannot view {}: {e}", path.display());
        let path = path.canonicalize().map_err(fail)?;
        let bytes = std::fs::read(&path).map_err(fail)?;
        let meta = std::fs::metadata(&path).map_err(fail)?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_nanos()).ok())
            .unwrap_or(0);
        let hash = FileHash::Content(Hash::of(&bytes));
        Ok(FileView { path, hash, size: meta.len(), mtime, git: None })
    }

    fn header(&self, view: &FileView) -> String {
        view.path.display().to_string()
    }

    fn guard(&self, _path: &Path, _content: Option<&[u8]>) -> Result<(), String> {
        Ok(())
    }

    fn observe(
        &self,
        _tx: &mut Tx<'_>,
        _step_id: Seq,
        _view: Option<&FileView>,
    ) -> log::Result<()> {
        Ok(())
    }
}
