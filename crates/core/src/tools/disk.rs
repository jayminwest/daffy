//! What the file tracker (`agentd/files.md`) reads from the disk: `stat`,
//! the file hash and the bytes of `state.md`. It reads them as the tool
//! user (`ToolUser::stats`, `seen`, `bytes`: `agentd/vm.md`, "What agentd
//! does as `agent`"), so a symlink that a tool plants reaches only what the
//! tool user can read. Invariant 7 of `agentd/files.md`: nothing here opens
//! a file that is not a regular file. `stat` does not open; every open is
//! non-blocking and checks the type with `fstat` before it reads, so a FIFO
//! never blocks.

use std::fs::{File, Metadata};
use std::io::Read as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Hash;
use crate::log::payloads::FileHash;

/// The size and mtime of a regular file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stat {
    pub size: u64,
    /// Unix ns.
    pub mtime: i64,
}

impl Stat {
    fn of(meta: &Metadata) -> Self {
        let mtime = meta.mtime().saturating_mul(1_000_000_000).saturating_add(meta.mtime_nsec());
        Self { size: meta.len(), mtime }
    }
}

/// A regular file as the tracker identifies it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub hash: FileHash,
    pub stat: Stat,
}

/// The stat of the regular file at `path`, following symlinks. `None` if
/// the file is gone, cannot be reached or is not a regular file. Does not
/// open the file.
pub(super) fn stat(path: &Path) -> Option<Stat> {
    let meta = std::fs::metadata(path).ok()?;
    meta.is_file().then(|| Stat::of(&meta))
}

/// Hashes the regular file at `path`. A file over `max_hash_bytes` is
/// identified by its size and mtime and is not read.
///
/// # Errors
///
/// A text that names the path when the file is gone, unreadable or not a
/// regular file.
pub(super) fn seen(path: &Path, max_hash_bytes: u64) -> Result<Seen, String> {
    let (file, stat) = open_regular(path)?;
    if stat.size > max_hash_bytes {
        let hash = FileHash::SizeMtime { size: stat.size, mtime: stat.mtime };
        return Ok(Seen { hash, stat });
    }
    let bytes = read_all(file, path)?;
    Ok(Seen { hash: FileHash::Content(Hash::of(&bytes)), stat })
}

/// The bytes and stat of the regular file at `path`; `None` if the file is
/// gone, unreadable or not a regular file.
pub(super) fn bytes(path: &Path) -> Option<(Vec<u8>, Stat)> {
    let (file, stat) = open_regular(path).ok()?;
    Some((read_all(file, path).ok()?, stat))
}

fn open_regular(path: &Path) -> Result<(File, Stat), String> {
    let fail = |e: std::io::Error| format!("cannot read {}: {e}", path.display());
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits())
        .open(path)
        .map_err(fail)?;
    let meta = file.metadata().map_err(fail)?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    Ok((file, Stat::of(&meta)))
}

fn read_all(mut file: File, path: &Path) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(bytes)
}
