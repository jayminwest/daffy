//! fleetd's DB errors. Each has a stable [`code`](FleetError::code); fleetd
//! maps `conflict` to exit 4 and every failure of start step 2 to exit 7
//! (`fleetd/supervision.md`, "Start").

use std::path::PathBuf;

use rusqlite::ErrorCode;

use crate::log::LogError;

/// Result alias for fleetd's DB.
pub type Result<T, E = FleetError> = std::result::Result<T, E>;

/// A failure of `fleet.db` or its lock that a caller can act on.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FleetError {
    /// Another fleetd holds the lock.
    #[error("{} is locked: another fleetd runs on this data directory", path.display())]
    Locked { path: PathBuf },
    /// `check_integrity` failed, or SQLite reported a corrupt file.
    #[error("fleet DB is corrupt: {detail}")]
    Corrupt { detail: String },
    /// The disk is full.
    #[error("disk full: {detail}")]
    DiskFull { detail: String },
    /// Any other SQLite, IO or encoding failure.
    #[error("fleet DB: {detail}")]
    Storage { detail: String },
}

impl FleetError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Locked { .. } => "conflict",
            Self::Corrupt { .. } => "db_corrupt",
            Self::DiskFull { .. } => "disk_full",
            Self::Storage { .. } => "error",
        }
    }

    /// What the operator can do about it.
    #[must_use]
    pub fn hint(&self) -> Option<&'static str> {
        Some(match self {
            Self::Locked { .. } => "stop the other fleetd first",
            Self::Corrupt { .. } => {
                "restore fleet.db from the exe.dev disk, or rebuild it (fleetd/supervision.md, \"Failures\")"
            }
            Self::DiskFull { .. } => "free space on the fleet VM's data filesystem",
            Self::Storage { .. } => {
                "fleetd's log on the fleet VM has the cause (journalctl -u fleetd); check its disk and fleet.db, then try again"
            }
        })
    }
}

impl From<rusqlite::Error> for FleetError {
    fn from(e: rusqlite::Error) -> Self {
        let detail = e.to_string();
        match e.sqlite_error_code() {
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => Self::Corrupt { detail },
            Some(ErrorCode::DiskFull) => Self::DiskFull { detail },
            _ => Self::Storage { detail },
        }
    }
}

impl From<std::io::Error> for FleetError {
    fn from(e: std::io::Error) -> Self {
        Self::Storage { detail: e.to_string() }
    }
}

impl From<serde_json::Error> for FleetError {
    fn from(e: serde_json::Error) -> Self {
        Self::Storage { detail: format!("payload: {e}") }
    }
}

/// The shared [`Lock`](crate::log::Lock) speaks of agentd; fleetd's own
/// words replace them.
impl From<LogError> for FleetError {
    fn from(e: LogError) -> Self {
        match e {
            LogError::Locked { path } => Self::Locked { path },
            LogError::Corrupt { detail } => Self::Corrupt { detail },
            LogError::DiskFull { detail } => Self::DiskFull { detail },
            other => Self::Storage { detail: other.to_string() },
        }
    }
}
