//! Log errors. Each has a stable [`code`](LogError::code); agentd maps codes to
//! exit codes (`agentd/startup.md`, "Exit codes"): `not_found` 3, `conflict` 4,
//! `log_too_new` 6, `db_corrupt` 7, every other code 1.

use std::path::PathBuf;

use rusqlite::ErrorCode;

use super::UpcastError;

/// Result alias for the log.
pub type Result<T, E = LogError> = std::result::Result<T, E>;

/// A log failure a caller can act on.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LogError {
    /// No DB at the path. agentd never makes a new agent at start.
    #[error("no agent DB at {}", path.display())]
    NotFound { path: PathBuf },
    /// `create` found a DB at the path.
    #[error("an agent DB already exists at {}", path.display())]
    Exists { path: PathBuf },
    /// Another process holds the lock.
    #[error("{} is locked: another agentd runs on this data directory", path.display())]
    Locked { path: PathBuf },
    /// `check_integrity` failed, or SQLite reported a corrupt file.
    #[error("agent DB is corrupt: {detail}")]
    Corrupt { detail: String },
    /// The log holds `(kind, v)` pairs this binary cannot read.
    #[error("the log is newer than this binary: it has {}", list(unknown))]
    TooNew { unknown: Vec<(String, u32)> },
    /// The DB's schema version (`PRAGMA user_version`) is past the migrations
    /// this binary knows: a rollback. Its log can hold a payload this binary
    /// would read as another variant (an image body as text, `core/log.md`,
    /// "Blobs", rule 9), and its next compaction would then delete a blob a
    /// later binary needs.
    #[error("the agent DB is at schema version {found}, newer than this binary's {known}")]
    TooNewSchema { found: u32, known: u32 },
    /// The disk is full. agentd stops starting new steps (`core/log.md`, "Failures").
    #[error("disk full: {detail}")]
    DiskFull { detail: String },
    /// A stored payload of a known `(kind, v)` does not match its schema.
    #[error("event {seq}: {source}")]
    BadPayload { seq: u64, source: UpcastError },
    /// Any other SQLite or IO failure.
    #[error("agent DB: {detail}")]
    Storage { detail: String },
}

fn list(pairs: &[(String, u32)]) -> String {
    pairs.iter().map(|(k, v)| format!("({k}, v{v})")).collect::<Vec<_>>().join(", ")
}

impl LogError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound { .. } => "not_found",
            Self::Exists { .. } | Self::Locked { .. } => "conflict",
            Self::Corrupt { .. } | Self::BadPayload { .. } => "db_corrupt",
            Self::TooNew { .. } | Self::TooNewSchema { .. } => "log_too_new",
            Self::DiskFull { .. } => "disk_full",
            Self::Storage { .. } => "error",
        }
    }

    /// What the operator can do about it.
    #[must_use]
    pub fn hint(&self) -> Option<&'static str> {
        Some(match self {
            Self::NotFound { .. } => {
                "run `agentd init --data <dir>` to make a new agent, or restore the DB"
            }
            Self::Exists { .. } => "use the existing agent, or pick another data directory",
            Self::Locked { .. } => "stop the other agentd first",
            Self::Corrupt { .. } | Self::BadPayload { .. } => {
                "restore the DB from the fleetd replica (agentd/replication.md)"
            }
            Self::TooNew { .. } | Self::TooNewSchema { .. } => "deploy a newer agentd binary",
            Self::DiskFull { .. } => "free space on the data filesystem",
            Self::Storage { .. } => return None,
        })
    }
}

impl From<rusqlite::Error> for LogError {
    fn from(e: rusqlite::Error) -> Self {
        let detail = e.to_string();
        match e.sqlite_error_code() {
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => Self::Corrupt { detail },
            Some(ErrorCode::DiskFull) => Self::DiskFull { detail },
            _ => Self::Storage { detail },
        }
    }
}

impl From<std::io::Error> for LogError {
    fn from(e: std::io::Error) -> Self {
        Self::Storage { detail: e.to_string() }
    }
}

impl From<serde_json::Error> for LogError {
    fn from(e: serde_json::Error) -> Self {
        Self::Storage { detail: format!("encode payload: {e}") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sqlite(code: i32) -> rusqlite::Error {
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None)
    }

    #[test]
    fn codes_are_stable_and_name_the_fix() {
        let p = PathBuf::from("/data/agent.db");
        let cases: Vec<(LogError, &str, &str)> = vec![
            (LogError::NotFound { path: p.clone() }, "not_found", "agentd init"),
            (LogError::Exists { path: p.clone() }, "conflict", "existing agent"),
            (LogError::Locked { path: p }, "conflict", "other agentd"),
            (LogError::Corrupt { detail: "x".into() }, "db_corrupt", "replica"),
            (LogError::TooNew { unknown: vec![("x".into(), 2)] }, "log_too_new", "newer"),
            (LogError::TooNewSchema { found: 6, known: 4 }, "log_too_new", "newer"),
            (LogError::DiskFull { detail: "x".into() }, "disk_full", "free space"),
        ];
        for (err, code, hint) in cases {
            assert_eq!(err.code(), code, "{err}");
            assert!(err.hint().unwrap().contains(hint), "{err}");
        }
        let storage = LogError::Storage { detail: "x".into() };
        assert_eq!((storage.code(), storage.hint()), ("error", None));
        let bad = LogError::BadPayload {
            seq: 4,
            source: UpcastError::Decode { kind: "k".into(), v: 1, detail: "d".into() },
        };
        assert_eq!(bad.code(), "db_corrupt");
        assert!(bad.to_string().starts_with("event 4: "), "{bad}");
    }

    #[test]
    fn too_new_lists_every_unknown_pair() {
        let err = LogError::TooNew { unknown: vec![("a".into(), 2), ("b".into(), 1)] };
        assert_eq!(err.to_string(), "the log is newer than this binary: it has (a, v2), (b, v1)");
    }

    #[test]
    fn sqlite_codes_map_to_log_codes() {
        assert_eq!(LogError::from(sqlite(rusqlite::ffi::SQLITE_CORRUPT)).code(), "db_corrupt");
        assert_eq!(LogError::from(sqlite(rusqlite::ffi::SQLITE_NOTADB)).code(), "db_corrupt");
        assert_eq!(LogError::from(sqlite(rusqlite::ffi::SQLITE_FULL)).code(), "disk_full");
        assert_eq!(LogError::from(sqlite(rusqlite::ffi::SQLITE_BUSY)).code(), "error");
        assert_eq!(LogError::from(std::io::Error::other("x")).code(), "error");
    }
}
