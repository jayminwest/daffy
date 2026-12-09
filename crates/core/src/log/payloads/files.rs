//! File changes (`agentd/files.md`). The file view is
//! [`crate::tools::FileView`]. File mtimes are unix ns, as integers: change
//! detection needs ns precision.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::Hash;

/// Who changed a tracked file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeCause {
    /// A tool step changed it without a view; the event's `step_id` is set.
    Step,
    /// It changed outside every step.
    External,
}

/// Event kind `file_changed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileChanged {
    pub path: PathBuf,
    /// `None` if the file was gone (v2; always set in v1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_hash: Option<FileHash>,
    /// `None` if the file is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_hash: Option<FileHash>,
    /// `None` if the file is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// `None` if the file is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Unix ns.
    pub mtime: Option<i64>,
    pub cause: ChangeCause,
}

/// A tracked file's identity: its content hash, or for a file over
/// `files.max_hash_bytes`, its size and mtime (`size:<n>:mtime:<ns>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FileHash {
    Content(Hash),
    /// `mtime` is unix ns.
    SizeMtime {
        size: u64,
        mtime: i64,
    },
}

/// A string that is neither form of [`FileHash`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "invalid file hash {value:?}: want \"sha256:<64 hex>\" or \"size:<bytes>:mtime:<unix ns>\""
)]
pub struct FileHashError {
    /// The rejected input.
    pub value: String,
}

impl fmt::Display for FileHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Content(h) => h.fmt(f),
            Self::SizeMtime { size, mtime } => write!(f, "size:{size}:mtime:{mtime}"),
        }
    }
}

impl FromStr for FileHash {
    type Err = FileHashError;

    fn from_str(s: &str) -> Result<Self, FileHashError> {
        let bad = || FileHashError { value: s.to_owned() };
        if let Some(rest) = s.strip_prefix("size:") {
            let (size, mtime) = rest.split_once(":mtime:").ok_or_else(bad)?;
            let size = size.parse().map_err(|_| bad())?;
            let mtime = mtime.parse().map_err(|_| bad())?;
            return Ok(Self::SizeMtime { size, mtime });
        }
        s.parse().map(Self::Content).map_err(|_| bad())
    }
}

impl Serialize for FileHash {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for FileHash {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_hash_has_two_wire_forms() {
        let content = FileHash::Content(Hash::of(b"a"));
        let big = FileHash::SizeMtime { size: 9, mtime: 1_700_000_000_123_456_789 };
        for h in [content, big] {
            let json = serde_json::to_string(&h).unwrap();
            assert_eq!(serde_json::from_str::<FileHash>(&json).unwrap(), h);
        }
        assert_eq!(FileHash::SizeMtime { size: 9, mtime: 5 }.to_string(), "size:9:mtime:5");
        for bad in ["", "size:9", "size:x:mtime:1", "size:1:mtime:y", "sha256:00"] {
            let err = bad.parse::<FileHash>().unwrap_err();
            assert!(err.to_string().contains("size:<bytes>"), "{err}");
        }
        assert!(serde_json::from_str::<FileHash>("\"nope\"").is_err());
    }
}
