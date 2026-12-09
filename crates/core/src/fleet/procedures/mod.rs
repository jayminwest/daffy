//! fleetd's procedures (`fleetd/procedures.md`, "Data"): the `procedures`
//! table, every version of every procedure file, and the save that adds one.
//!
//! As definitions' versions (`fleet::definitions`): rows are never updated
//! or deleted, a revert is a new version with an old text and `saved_by =
//! revert`, and a text equal to the latest adds no row. Unlike a
//! definition, fleetd never edits the text: a procedure has no `version`
//! line. The `meta` column holds [`procedure::parse`]'s meta with its
//! defaults, so no reader of a version parses the text again.
//!
//! [`procedure::parse`]: crate::procedure::parse

pub mod budget;
pub mod caps;
pub mod follow;
pub mod hook;
pub mod kill;
mod life;
pub mod logs;
pub mod notify;
mod queue;
mod reads;
mod redo;
pub mod runner;
pub mod schedule;
mod spend;
mod store;
pub mod triggers;

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{FleetError, FleetKind, Schema};
use crate::procedure::{Meta, MetaError, render};
use crate::{Hash, Timestamp};

pub use caps::{CapChange, Caps, ProcCapSet, caps, set_caps};
pub use life::{remove, set_enabled};
pub use queue::{
    RunQueued, RunRefused, Start, manual_input, queue, queue_in, queue_quiet, startable, starting,
};
pub use reads::{
    Call, Listed, PassRow, RunFilter, RunRow, journal, journal_at, meta_fields, next_fire, passes,
    procedures, run, runs, vm_size,
};
pub use redo::{RESUMABLE, RunResumed, fork, resume};
pub use spend::{cost_since, run_costs};
pub use store::{add, check, get, latest, list, revert, save, save_on};

/// The `saved_by` of a version that `revert` saved.
pub const REVERT: &str = "revert";

/// The procedures feature's tables. Never rename `procedures`. Tokens
/// and schedules add their tables as later migrations of this list; runs,
/// passes and caps are features of their own (`runs::SCHEMA`,
/// `passes::SCHEMA`, [`caps::SCHEMA`]).
pub const SCHEMA: Schema = Schema {
    feature: "procedures",
    migrations: &[
        // 1: the procedures and their versions.
        "CREATE TABLE procedures (
           name       TEXT    PRIMARY KEY,
           created_at INTEGER NOT NULL,
           created_by TEXT    NOT NULL,
           enabled    INTEGER NOT NULL DEFAULT 1,
           deleted_at INTEGER,
           deleted_by TEXT
         );
         CREATE TABLE procedure_versions (
           procedure TEXT    NOT NULL REFERENCES procedures(name),
           version   INTEGER NOT NULL,
           text      TEXT    NOT NULL,
           sha256    TEXT    NOT NULL,
           meta      TEXT    NOT NULL,
           saved_at  INTEGER NOT NULL,
           saved_by  TEXT    NOT NULL,
           comment   TEXT    NOT NULL DEFAULT '',
           PRIMARY KEY (procedure, version)
         );",
    ],
};

/// The fleet's options that a save checks a text against
/// (`fleetd/procedures.md`, "Config": `daffy.fleet.proc.*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    /// `sizes`: the values `vm.size` may take.
    pub sizes: Vec<String>,
    /// `maxTimeout`: the largest `limits.timeout`.
    pub max_timeout: Duration,
    /// `maxFile`: the largest file, in bytes.
    pub max_file: usize,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            sizes: vec!["default".into()],
            max_timeout: Duration::from_hours(6),
            max_file: 256 * 1024,
        }
    }
}

/// A version without its text: a row of `daffy proc log`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionHead {
    pub procedure: String,
    /// 1, 2, 3, ... per procedure, no gaps.
    pub version: u64,
    /// Of the text.
    pub sha256: Hash,
    pub saved_at: Timestamp,
    /// `operator`, `dashboard:<email>`, `agent:<name>` or `revert`.
    pub saved_by: String,
    pub comment: String,
}

impl VersionHead {
    /// The glossary version: `v<n> (sha256:<first 12 hex>)`.
    #[must_use]
    pub fn label(&self) -> String {
        format!("v{} (sha256:{})", self.version, &self.sha256.hex()[..12])
    }
}

/// One row of `procedure_versions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Version {
    #[serde(flatten)]
    pub head: VersionHead,
    /// The file, byte for byte.
    pub text: String,
    /// Its meta, with the defaults.
    pub meta: Meta,
}

/// What a save did.
#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    /// The new version, or the latest when the text equals it.
    pub version: Version,
    /// Whether a row was added.
    pub added: bool,
}

/// Kind `procedure_saved`: a new row in `procedure_versions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcedureSaved {
    pub procedure: String,
    pub version: u64,
}

impl FleetKind for ProcedureSaved {
    const KIND: &'static str = "procedure_saved";
    const V: u32 = 1;
}

/// Kind `procedure_deleted`: `daffy proc rm`. The rows stay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcedureDeleted {
    pub procedure: String,
}

impl FleetKind for ProcedureDeleted {
    const KIND: &'static str = "procedure_deleted";
    const V: u32 = 1;
}

/// Kind `procedure_restored`: an `add` of a deleted name brought it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcedureRestored {
    pub procedure: String,
}

impl FleetKind for ProcedureRestored {
    const KIND: &'static str = "procedure_restored";
    const V: u32 = 1;
}

/// Kind `procedure_enabled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcedureEnabled {
    pub procedure: String,
}

impl FleetKind for ProcedureEnabled {
    const KIND: &'static str = "procedure_enabled";
    const V: u32 = 1;
}

/// Kind `procedure_disabled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcedureDisabled {
    pub procedure: String,
}

impl FleetKind for ProcedureDisabled {
    const KIND: &'static str = "procedure_disabled";
    const V: u32 = 1;
}

/// A failed procedures request. Each has a stable [`code`](ProcedureError::code).
#[derive(Debug, thiserror::Error)]
pub enum ProcedureError {
    /// No procedure of this name.
    #[error("no procedure {name}")]
    NotFound { name: String },
    /// The procedure has no such version.
    #[error("procedure {name} has no version {version}")]
    NoVersion { name: String, version: u64 },
    /// `add` of a name that is in `procedures`.
    #[error("procedure {name} exists")]
    Exists { name: String },
    /// A write to a procedure that `rm` deleted; its rows stay readable.
    #[error("procedure {name} is deleted")]
    Deleted { name: String },
    /// A save from a version that is not the latest (the dashboard's
    /// editor): no row was added.
    #[error("procedure {name} is at v{latest}; the text was made from v{base}")]
    Stale { name: String, base: u64, latest: u64 },
    /// `rm` of a procedure with runs that have not ended.
    #[error("procedure {name} has runs that have not ended: {}", list_runs(runs))]
    Busy { name: String, runs: Vec<u64> },
    /// No run of this number.
    #[error("no run {run}")]
    NoRun { run: u64 },
    /// The save checks failed; no row was added.
    #[error("the procedure is not valid:\n{}", render(.errors).trim_end())]
    Invalid { errors: Vec<MetaError> },
    /// A trigger that queues no run: `kill_switch`, `disabled`,
    /// `queue_full` or `too_deep` (`fleetd/procedures.md`, "Triggers").
    #[error("{message}")]
    Refused { code: &'static str, message: String, hint: String },
    /// A runner API request of a pass that is not its run's current one.
    #[error("pass {pass} of run {run} is not the run's current pass")]
    StalePass { run: u64, pass: u32 },
    /// A runner API request of a run that has ended.
    #[error("run {run} has ended: {status}")]
    RunEnded { run: u64, status: String },
    /// `cancel` of a run that has ended.
    #[error("run {run} has ended: {status}")]
    Ended { run: u64, status: String },
    /// `resume` of a run that has not ended, that succeeded, or that ended
    /// with a code only a fork gets past.
    #[error("run {run} is not resumable: {status}{}", code.as_deref().map(|c| format!(" ({c})")).unwrap_or_default())]
    NotResumable { run: u64, status: String, code: Option<String> },
    /// `fork` of a run that has not ended.
    #[error("run {run} has not ended: {status}")]
    NotEnded { run: u64, status: String },
    /// The caps of a procedure could not be read (a missing table, a
    /// corrupt row). No row is no caps; a failed read is this error, never
    /// a `model_not_allowed` refusal.
    #[error("cannot read the caps of procedure {procedure}: {source}")]
    Caps { procedure: String, source: FleetError },
    #[error(transparent)]
    Run(#[from] crate::procedure::runs::RunError),
    #[error(transparent)]
    Fleet(#[from] FleetError),
}

impl ProcedureError {
    /// A [`ProcedureError::Refused`].
    #[must_use]
    pub fn refused(code: &'static str, message: String, hint: &str) -> Self {
        Self::Refused { code, message, hint: hint.to_owned() }
    }
}

impl From<rusqlite::Error> for ProcedureError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Fleet(e.into())
    }
}

impl ProcedureError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound { .. }
            | Self::NoVersion { .. }
            | Self::Deleted { .. }
            | Self::NoRun { .. } => "not_found",
            Self::Exists { .. }
            | Self::Busy { .. }
            | Self::Ended { .. }
            | Self::NotResumable { .. }
            | Self::NotEnded { .. }
            | Self::Stale { .. } => "conflict",
            Self::Invalid { .. } => "invalid",
            Self::Refused { code, .. } => code,
            Self::StalePass { .. } => "stale_pass",
            Self::RunEnded { .. } => "run_ended",
            Self::Run(e) => e.code(),
            Self::Caps { source, .. } | Self::Fleet(source) => source.code(),
        }
    }

    /// What the operator can do about it.
    #[must_use]
    pub fn hint(&self) -> Option<String> {
        Some(match self {
            Self::NotFound { name } => format!("add it with 'daffy proc add {name} <file>'"),
            Self::NoVersion { name, .. } => format!("run 'daffy proc log {name}' for its versions"),
            Self::Exists { name } => {
                format!("save a new version with 'daffy proc push {name} <file>'")
            }
            Self::Deleted { name } => {
                format!("add it again with 'daffy proc add {name} <file>'")
            }
            Self::Stale { latest, .. } => {
                format!("merge your change into v{latest} below, then save again")
            }
            Self::Busy { name, .. } => {
                format!("wait for them to end; 'daffy proc runs {name}' lists them")
            }
            Self::NoRun { .. } => "run 'daffy proc runs' for the runs".into(),
            Self::Invalid { .. } => "fix each field above, then save again".into(),
            Self::Refused { hint, .. } => hint.clone(),
            Self::StalePass { .. } | Self::RunEnded { .. } => "the runner stops".into(),
            Self::Ended { run, .. } => format!("'daffy proc status {run}' shows how it ended"),
            Self::NotResumable { run, status, .. } if !runner::ENDED.contains(&status.as_str()) => {
                format!("it has not ended; 'daffy proc cancel {run}' ends it")
            }
            Self::NotResumable { run, .. } => {
                format!(
                    "fork it instead: daffy proc fork {run} --at <n> ('daffy proc status {run}' lists its calls)"
                )
            }
            Self::NotEnded { run, .. } => {
                format!("wait for it to end, or 'daffy proc cancel {run}'")
            }
            Self::Caps { source, .. } => match source {
                FleetError::Storage { .. } => "fleetd makes procedure_caps at start (feature proc_caps): check fleetd's log, then restart it".to_owned(),
                other => other.hint().unwrap_or_default().to_owned(),
            },
            Self::Run(e) => return e.hint().map(str::to_owned),
            Self::Fleet(e) => return e.hint().map(str::to_owned),
        })
    }
}

fn list_runs(runs: &[u64]) -> String {
    runs.iter().map(u64::to_string).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod budget_tests;
#[cfg(test)]
mod runner_tests;
#[cfg(test)]
mod spend_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod triggers_tests;
