//! Replication (`spec/agentd/replication.md`): each agentd pushes its log
//! to fleetd as an append-only replica, one SQLite file per agent with the
//! schema of the log plus the `replica` row.
//!
//! - fleetd's side: [`Replica`]. [`Replica::accept`] runs the four checks
//!   (`wrong_agent`, `stale_epoch`, `behind`/`diverged`, contiguous seqs)
//!   and writes rows, blobs and purge rewrites in one transaction;
//!   [`Replica::check_new`] runs them before fleetd makes a replica file;
//!   [`Replica::restore`] and [`Replica::restore_file`] are the restore.
//! - agentd's side: [`check_start`] before the first push, [`batch`],
//!   the next request after the acknowledged row, and [`resume`] after a
//!   `diverged` resend. The HTTP and the task are
//!   agentd's; the routes are fleetd's `replication` feature.
//!
//! - The dashboard's reads: [`read`] (log pages, one event, inbox items,
//!   timers), each on a read-only connection.
//!
//! The wire types here are the request and answer bodies of `POST
//! /v1/replica` and `GET /v1/replica/state`.

mod push;
pub mod read;
mod store;

use std::fmt;
use std::path::{Path, PathBuf};

use rusqlite::{OpenFlags, OptionalExtension};

use serde::{Deserialize, Serialize};

use crate::fleet::{FleetKind, Schema};
use crate::log::{LogError, Row};
use crate::{Hash, Seq, Timestamp};

pub use push::{batch, check_start, resume};
pub use store::{Replica, ReplicaRow, Restore};

/// The directory of the replicas in fleetd's data directory.
pub const DIR: &str = "replicas";

/// `agent`'s replica file in fleetd's data directory `data`. A child's
/// `agent` is its path, so its file is under its parent's name:
/// `replicas/pm/lead.db`, `replicas/pm/lead/sub-3.db` (M7, A6).
#[must_use]
pub fn file(data: &Path, agent: &str) -> PathBuf {
    data.join(DIR).join(format!("{agent}.db"))
}

/// The code of fleetd's alert for a replica file it cannot read
/// (`agentd/replication.md`, "Failures").
pub const CORRUPT_ALERT: &str = "replica_corrupt";

/// Whether `e` from a replica means the file is corrupt: only
/// `daffy replica rebuild` repairs it.
#[must_use]
pub fn is_corrupt(e: &LogError) -> bool {
    matches!(e, LogError::Corrupt { .. } | LogError::BadPayload { .. })
}

/// The text of [`CORRUPT_ALERT`] for `agent`'s replica.
#[must_use]
pub fn corrupt_text(agent: &str, e: &LogError) -> String {
    format!(
        "the replica of {agent} is corrupt ({e}). fleetd refuses its pushes, so its model calls wait. Run daffy replica rebuild {agent} on the fleet VM: the agent then sends its whole log again."
    )
}

/// The definition version the agent runs (`fleetd/definitions.md`,
/// "Running version"): the `version` line of the last `definition_loaded`
/// in the replica at `path`. `None` without a replica, without such an
/// event, or for a text with no version line. Reads on a connection of
/// its own: the replica's writer is not held.
///
/// # Errors
///
/// SQLite failures on a replica file that exists.
pub fn running(path: &Path) -> Result<Option<u64>, LogError> {
    let text = running_text(path)?;
    Ok(text.as_deref().and_then(crate::definition::number))
}

/// The text of the definition the agent runs: that of the last
/// `definition_loaded` in the replica at `path`, as [`running`] reads it.
///
/// # Errors
///
/// SQLite failures on a replica file that exists.
pub fn running_text(path: &Path) -> Result<Option<String>, LogError> {
    last_field(path, "definition_loaded", "$.text")
}

/// The binary the agent last started with: the `binary` of the last
/// `agentd_started` in the replica at `path`, such as `agentd 0.1.0
/// (a1b2c3d4e5f6)`. `None` without a replica or without such an event.
///
/// # Errors
///
/// SQLite failures on a replica file that exists.
pub fn binary(path: &Path) -> Result<Option<String>, LogError> {
    last_field(path, "agentd_started", "$.binary")
}

fn last_field(path: &Path, kind: &str, field: &str) -> Result<Option<String>, LogError> {
    if !path.exists() {
        return Ok(None);
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = rusqlite::Connection::open_with_flags(path, flags)?;
    let value: Option<Option<String>> = conn
        .query_row(
            "SELECT json_extract(payload, ?2) FROM events
             WHERE kind = ?1 ORDER BY seq DESC LIMIT 1",
            rusqlite::params![kind, field],
            |r| r.get(0),
        )
        .optional()?;
    Ok(value.flatten())
}

/// The replication feature's `fleet.db` tables: none. Its data is the
/// replica files; its operator actions are `fleet_events` rows.
pub const SCHEMA: Schema = Schema { feature: "replication", migrations: &[] };

/// The row fleetd has for seq `seq`: the cursor of a push.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct After {
    pub seq: Seq,
    /// [`Row::hash`] of that row; [`Row::none_hash`] at seq 0.
    pub hash: Hash,
}

impl After {
    /// Before the first event.
    #[must_use]
    pub fn start() -> Self {
        Self { seq: Seq(0), hash: Row::none_hash() }
    }
}

/// Who the log says it is: its `agent` row without the epoch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushAgent {
    /// The log's path: the VM's agent, or a child's `x-daffy-agent` (M7).
    pub name: String,
    pub created_at: Timestamp,
    /// A child's parent path; `None` for the VM's agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

/// A blob that an event of the push refers to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireBlob {
    pub hash: Hash,
    pub size: u64,
    pub bytes_b64: String,
}

/// The new payload of a purged row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rewrite {
    pub seq: Seq,
    pub payload: String,
}

/// `POST /v1/replica`. No events: a heartbeat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Push {
    pub epoch: u64,
    pub agent: PushAgent,
    pub after: After,
    pub events: Vec<Row>,
    #[serde(default)]
    pub blobs: Vec<WireBlob>,
    #[serde(default)]
    pub rewrites: Vec<Rewrite>,
    /// agentd's last committed seq.
    pub agent_seq: Seq,
}

/// `200` to a push: the replica's new cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accepted {
    pub replicated_seq: Seq,
    /// The hash of the replica's row at `replicated_seq`: the next push's
    /// `after.hash`.
    pub last_hash: Hash,
}

/// `GET /v1/replica/state`. `epoch` is `None` when fleetd has no replica
/// for the agent yet: the first push makes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub epoch: Option<u64>,
    pub replicated_seq: Seq,
    pub last_hash: Hash,
}

/// Why fleetd refused a push (`409`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reject {
    /// The push starts after the replica's last row: send from there.
    Behind,
    /// A row differs from the replica's.
    Diverged,
    /// The push is from another epoch than fleetd accepts: an old disk.
    StaleEpoch,
    /// The log is not the calling VM's agent: a clone.
    WrongAgent,
}

impl Reject {
    /// The stable code.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Behind => "behind",
            Self::Diverged => "diverged",
            Self::StaleEpoch => "stale_epoch",
            Self::WrongAgent => "wrong_agent",
        }
    }

    fn hint(self, agent: &str) -> String {
        match self {
            Self::Behind => "send the events after replicated_seq".into(),
            Self::Diverged | Self::StaleEpoch | Self::WrongAgent => format!(
                "if this VM is a clone, stop it; if not, run daffy restore {agent} on the fleet VM"
            ),
        }
    }
}

impl fmt::Display for Reject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

/// The `409` body: `error` is the [`Reject`] code (`code` repeats it for
/// readers of `{error, code, hint}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub error: Reject,
    pub code: String,
    pub replicated_seq: Seq,
    pub last_hash: Hash,
    pub hint: String,
}

impl Refusal {
    fn new(why: Reject, row: &ReplicaRow, agent: &str) -> Self {
        Self {
            error: why,
            code: why.code().to_owned(),
            replicated_seq: row.replicated_seq,
            last_hash: row.last_hash.clone(),
            hint: why.hint(agent),
        }
    }

    /// `wrong_agent` to a request whose `x-daffy-agent` fleetd does not
    /// take, before any replica is read: `text` names the value and the fix.
    #[must_use]
    pub fn wrong_agent(text: String) -> Self {
        let why = Reject::WrongAgent;
        Self {
            error: why,
            code: why.code().to_owned(),
            replicated_seq: Seq(0),
            last_hash: Row::none_hash(),
            hint: text,
        }
    }
}

/// A push fleetd did not store.
#[derive(Debug, thiserror::Error)]
pub enum AcceptError {
    /// One of the checks refused it (`409`).
    #[error("fleetd refused the push: {}", .0.error)]
    Refused(Box<Refusal>),
    /// The request is malformed (`400`): seqs not contiguous, rewrites that
    /// do not match `events_purged`, a blob whose bytes have another hash.
    #[error("bad push: {0}")]
    Invalid(String),
    /// The replica's DB failed (`500`; `disk_full` is `507`).
    #[error(transparent)]
    Log(#[from] LogError),
}

/// Kind `restore_started` (`fleetd/supervision.md`, "fleetd's log"):
/// `daffy restore <agent>` set a new epoch. Events after `replicated_seq`
/// are lost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreStarted {
    pub epoch: u64,
    pub replicated_seq: Seq,
}

impl FleetKind for RestoreStarted {
    const KIND: &'static str = "restore_started";
    const V: u32 = 1;
}

/// Kind `replica_rebuilt`: `daffy replica rebuild <agent>` emptied the
/// replica; the agent sends its whole log again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplicaRebuilt {
    pub epoch: u64,
    /// The replica's `replicated_seq` before, or 0 if it could not be read.
    pub replicated_seq: Seq,
}

impl FleetKind for ReplicaRebuilt {
    const KIND: &'static str = "replica_rebuilt";
    const V: u32 = 1;
}

#[cfg(test)]
mod child_tests;
#[cfg(test)]
mod tests;
