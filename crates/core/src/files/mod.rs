//! `daffy files` (`fleetd/dashboard.md`, "Files"): a read-only look at an
//! agent VM's files, as the user that runs it. fleetd runs it as `agent`
//! (sudo, through `daffy-exe-api`), so the page sees what the agent's tools
//! see. [`ls`] lists a directory, [`cat`] reads a file. Neither writes,
//! opens a socket or needs agentd.
//!
//! - The path is base64 on the command line ([`decode`]): no shell quoting
//!   is needed, and a path cannot add a command.
//! - A path is absolute, or starts with `~`: the home of the user that runs
//!   it. The answer names the path with symlinks resolved, as a file view
//!   does (`agentd/files.md`).
//! - [`cat`] never blocks on a FIFO: it opens without blocking and reads
//!   only a regular file.
//!
//! [`views`] is the fleet's side: the agent's last view of each file in its
//! context, from its replica, and the [`Mark`] the page shows for it.

mod views;

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata};
use std::io::{self, Read as _};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::Hash;
use crate::tools::GitInfo;

pub use views::{Context, Mark, context, mark, state_path};

/// `dashboard.dir_max`'s default: the entries of one listing.
pub const LIMIT: u32 = 1000;

/// `dashboard.file_max`'s default: the bytes of one file's text.
pub const MAX: u64 = 256 * 1024;

/// git on a NixOS VM. Under sudo from exe.dev's exec shell there is no
/// NixOS `PATH`; elsewhere `git` is looked up in `PATH`.
const GIT: &str = "/run/current-system/sw/bin/git";

/// What a directory entry is. A symlink is not followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    File,
    Dir,
    Symlink,
    /// A FIFO, socket or device.
    Other,
}

/// One entry of a listing, from `lstat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    /// Unix ns, as a file view's.
    pub mtime: i64,
    /// The permission bits in octal, such as `0644`.
    pub mode: String,
    /// A symlink's target as it is written; `None` for any other kind.
    pub target: Option<String>,
}

/// `daffy files ls`: a directory's entries by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    /// Absolute, symlinks resolved.
    pub path: String,
    pub entries: Vec<Entry>,
    /// The directory has more entries than the limit: these are the first
    /// by name.
    pub truncated: bool,
}

/// `daffy files cat`: one regular file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Content {
    /// Absolute, symlinks resolved.
    pub path: String,
    pub size: u64,
    /// Unix ns.
    pub mtime: i64,
    /// Of the whole file, also when `text` is cut.
    pub sha256: Hash,
    /// `None` when the file is not in a git work tree.
    pub git: Option<GitInfo>,
    /// The bytes read have a NUL, or are not UTF-8.
    pub binary: bool,
    /// The file is longer than the limit: `text` is its start.
    pub truncated: bool,
    /// The first bytes up to the limit; `None` for a binary file.
    pub text: Option<String>,
}

/// Why `daffy files` has no answer. Each has a stable [`FilesError::code`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FilesError {
    #[error("{path} does not exist")]
    NotFound { path: String },
    #[error("{path} is not a directory")]
    NotADir { path: String },
    #[error("{path} is not a regular file")]
    NotAFile { path: String },
    #[error("cannot read {path}: permission denied")]
    Denied { path: String },
    /// The path argument itself is wrong.
    #[error("{0}")]
    BadPath(String),
    #[error("cannot read {path}: {detail}")]
    Io { path: String, detail: String },
}

impl FilesError {
    /// The stable code: `not_found`, `invalid`, `denied` or `error`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound { .. } => "not_found",
            Self::NotADir { .. } | Self::NotAFile { .. } | Self::BadPath(_) => "invalid",
            Self::Denied { .. } => "denied",
            Self::Io { .. } => "error",
        }
    }

    /// What to do about it.
    #[must_use]
    pub fn hint(&self) -> Option<String> {
        match self {
            Self::NotFound { .. } => {
                Some("check the path; it is as the user that runs daffy files sees it".into())
            }
            Self::NotADir { .. } => Some("read a file with daffy files cat".into()),
            Self::NotAFile { .. } => Some("list a directory with daffy files ls".into()),
            Self::Denied { .. } => Some(
                "the OS permissions of the user that runs daffy files decide what it reads".into(),
            ),
            Self::BadPath(_) => Some("give an absolute path, or one that starts with ~".into()),
            Self::Io { .. } => None,
        }
    }
}

/// `path` as `--path-b64` takes it.
#[must_use]
pub fn encode(path: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(path.as_bytes())
}

/// The path of `--path-b64` (standard base64 of its bytes).
///
/// # Errors
///
/// [`FilesError::BadPath`] when it is not base64, or the path is empty or
/// relative.
pub fn decode(b64: &str) -> Result<PathBuf, FilesError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| FilesError::BadPath(format!("--path-b64 is not base64: {e}")))?;
    checked(PathBuf::from(OsString::from_vec(bytes)))
}

/// `path` if it is absolute or starts with `~`.
///
/// # Errors
///
/// [`FilesError::BadPath`] for an empty or relative path, or one with a NUL.
pub fn checked(path: PathBuf) -> Result<PathBuf, FilesError> {
    let shown = path.display().to_string();
    if path.as_os_str().as_bytes().contains(&0) {
        return Err(FilesError::BadPath(format!("the path {shown:?} has a NUL byte")));
    }
    if path.is_absolute() || path.starts_with("~") {
        Ok(path)
    } else {
        Err(FilesError::BadPath(format!("the path {shown:?} is not absolute")))
    }
}

/// `path` with a leading `~` replaced by `home`: the home of the user that
/// runs the effect (`core/tools.md`, "Paths"). `daffy files` and the agent's
/// tools expand `~` with this one rule, so a view's path is the path this
/// answers with for the same `~` path (`agentd/files.md`).
#[must_use]
pub fn expand(path: &Path, home: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => home.join(rest),
        Err(_) => path.to_owned(),
    }
}

/// The home of `uid` in `/etc/passwd`, if it has one: the `~` of a path
/// (`core/tools.md`, "Paths").
#[must_use]
pub fn home_of(uid: u32) -> Option<PathBuf> {
    nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid)).ok().flatten().map(|u| u.dir)
}

/// The first `limit` entries of the directory at `path`, by name.
///
/// # Errors
///
/// [`FilesError`]: the path is not there, not a directory, or not readable.
pub fn ls(path: &Path, limit: u32) -> Result<Listing, FilesError> {
    let dir = resolve(path)?;
    let meta = fs::metadata(&dir).map_err(io_error(&dir))?;
    if !meta.is_dir() {
        return Err(FilesError::NotADir { path: shown(&dir) });
    }
    let mut names: Vec<OsString> = fs::read_dir(&dir)
        .map_err(io_error(&dir))?
        .filter_map(|e| e.ok().map(|e| e.file_name()))
        .collect();
    names.sort();
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let truncated = names.len() > limit;
    names.truncate(limit);
    // An entry removed since the read is left out.
    let entries = names.iter().filter_map(|name| entry(&dir, name)).collect();
    Ok(Listing { path: shown(&dir), entries, truncated })
}

/// The regular file at `path`: its first `max` bytes as text, the sha256
/// of all of it, and where it sits in git.
///
/// # Errors
///
/// [`FilesError`]: the path is not there, not a regular file, or not
/// readable.
pub fn cat(path: &Path, max: u64) -> Result<Content, FilesError> {
    let path = resolve(path)?;
    let fail = io_error(&path);
    // O_NONBLOCK: an open of a FIFO returns at once; fstat then refuses it.
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits())
        .open(&path)
        .map_err(&fail)?;
    let meta = file.metadata().map_err(&fail)?;
    if !meta.is_file() {
        return Err(FilesError::NotAFile { path: shown(&path) });
    }
    let (head, sha256, total) = read(file, max).map_err(&fail)?;
    let truncated = total > max;
    let text = text_of(&head, truncated);
    Ok(Content {
        path: shown(&path),
        size: total,
        mtime: mtime(&meta),
        sha256,
        git: git(&path),
        binary: text.is_none(),
        truncated,
        text,
    })
}

/// The first `max` bytes, the hash of every byte, and how many there were.
fn read(mut file: File, max: u64) -> io::Result<(Vec<u8>, Hash, u64)> {
    let mut hasher = Sha256::new();
    let mut head = Vec::new();
    let mut buf = vec![0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let chunk = &buf[..n];
        hasher.update(chunk);
        let room = usize::try_from(max.saturating_sub(total)).unwrap_or(usize::MAX);
        head.extend_from_slice(&chunk[..n.min(room)]);
        total += n as u64;
    }
    let hash = format!("sha256:{:x}", hasher.finalize()).parse().map_err(io::Error::other)?;
    Ok((head, hash, total))
}

/// `head` as text, unless it has a NUL or is not UTF-8. A cut file may end
/// inside a character: that part is left out.
fn text_of(head: &[u8], truncated: bool) -> Option<String> {
    if head.contains(&0) {
        return None;
    }
    match std::str::from_utf8(head) {
        Ok(s) => Some(s.to_owned()),
        Err(e) if truncated && e.error_len().is_none() => {
            Some(String::from_utf8_lossy(&head[..e.valid_up_to()]).into_owned())
        }
        Err(_) => None,
    }
}

/// `path` with a leading `~` as the home of this process's user, symlinks
/// resolved.
fn resolve(path: &Path) -> Result<PathBuf, FilesError> {
    let path = checked(path.to_owned())?;
    let path = if path.starts_with("~") { expand(&path, &home()?) } else { path };
    path.canonicalize().map_err(io_error(&path))
}

fn home() -> Result<PathBuf, FilesError> {
    let uid = nix::unistd::geteuid();
    match home_of(uid.as_raw()) {
        Some(home) => Ok(home),
        None => Err(FilesError::BadPath(format!("uid {uid} has no home for ~"))),
    }
}

fn entry(dir: &Path, name: &OsStr) -> Option<Entry> {
    let path = dir.join(name);
    let meta = fs::symlink_metadata(&path).ok()?;
    let ty = meta.file_type();
    let kind = if ty.is_symlink() {
        Kind::Symlink
    } else if ty.is_dir() {
        Kind::Dir
    } else if ty.is_file() {
        Kind::File
    } else {
        Kind::Other
    };
    let target = (kind == Kind::Symlink)
        .then(|| fs::read_link(&path).ok().map(|t| t.to_string_lossy().into_owned()))
        .flatten();
    Some(Entry {
        name: name.to_string_lossy().into_owned(),
        kind,
        size: meta.len(),
        mtime: mtime(&meta),
        mode: format!("{:04o}", meta.mode() & 0o7777),
        target,
    })
}

/// Unix ns, as `agentd/files.md`'s `stat`.
fn mtime(meta: &Metadata) -> i64 {
    meta.mtime().saturating_mul(1_000_000_000).saturating_add(meta.mtime_nsec())
}

fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn io_error(path: &Path) -> impl Fn(io::Error) -> FilesError + '_ {
    move |e| {
        let path = shown(path);
        match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => FilesError::NotFound { path },
            io::ErrorKind::PermissionDenied => FilesError::Denied { path },
            _ => FilesError::Io { path, detail: e.to_string() },
        }
    }
}

/// The HEAD commit of the work tree of `path`, and whether the file
/// differs from it; `None` outside a work tree or without git. As
/// agentd's views (`agentd/files.md`), with no optional locks and no
/// fsmonitor: a read changes nothing in the repository.
fn git(path: &Path) -> Option<GitInfo> {
    let (dir, name) = (path.parent()?, path.file_name()?);
    let program = if Path::new(GIT).exists() { GIT } else { "git" };
    let run = |args: &[&OsStr]| {
        let out = Command::new(program)
            .args(["-c", "core.fsmonitor=false", "-C"])
            .arg(dir)
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status.success().then_some(out.stdout)
    };
    let head = run(&["rev-parse".as_ref(), "--verify".as_ref(), "-q".as_ref(), "HEAD".as_ref()])?;
    let commit = String::from_utf8(head).ok()?.trim().to_owned();
    let mut spec = OsString::from(":(literal)");
    spec.push(name);
    let status = run(&[
        "status".as_ref(),
        "--porcelain".as_ref(),
        "--ignored".as_ref(),
        "--".as_ref(),
        spec.as_os_str(),
    ])?;
    Some(GitInfo { commit, dirty: !status.is_empty() })
}

#[cfg(test)]
mod tests;
