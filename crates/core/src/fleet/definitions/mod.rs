//! fleetd's definitions (`fleetd/definitions.md`): the `agents` table, every
//! version of every agent's definition, and the save that adds one.
//!
//! fleetd's version always wins: agentd's sync task writes what
//! [`newer`] gives to its `definition.toml`. Rows are never updated or
//! deleted; a revert is a new version with an old text.
//!
//! `agents` is the fleet's list of agents, and from M7 of their subagents:
//! a subagent's row is `<agent>/<name>` with its `parent`, and its versions
//! pass `subset` against the parent's (A9, [`save_child`]). Other features
//! ask [`is_agent`] (the model proxy's check 1, replication's
//! `wrong_agent`), which knows the VMs' agents only.

mod binary;
mod store;
mod text;

use serde::{Deserialize, Serialize};

use super::{FleetError, FleetKind, Schema};
use crate::children::ChildPath;
use crate::definition::{self, FieldError};
use crate::{Hash, Timestamp};

pub use binary::{older_binary, semver};
pub use store::{
    add, get, is_agent, latest, list, newer, revert, revert_by, save, save_child, save_on, validate,
};
pub use text::{NIX_STORE, changed_fields, check, line_diff, stamp};

/// fleetd's model proxy as agentd reaches it (`fleetd/model-proxy.md`):
/// the only `provider.base_url` a fleet definition may set.
pub const PROXY_URL: &str = "https://fleetd.int.exe.xyz/v1";

/// The `saved_by` of a version that `revert` saved.
pub const REVERT: &str = "revert";

/// The definitions feature's tables. Never rename `definitions`.
pub const SCHEMA: Schema = Schema {
    feature: "definitions",
    migrations: &[
        // 1: the agents and their definition versions.
        "CREATE TABLE agents (
           name       TEXT    PRIMARY KEY,
           created_at INTEGER NOT NULL
         );
         CREATE TABLE definition_versions (
           agent    TEXT    NOT NULL REFERENCES agents(name),
           version  INTEGER NOT NULL,
           text     TEXT    NOT NULL,
           sha256   TEXT    NOT NULL,
           saved_at INTEGER NOT NULL,
           saved_by TEXT    NOT NULL,
           comment  TEXT    NOT NULL DEFAULT '',
           PRIMARY KEY (agent, version)
         );",
        // 2: a subagent's parent (M7); NULL for a VM's agent.
        "ALTER TABLE agents ADD COLUMN parent TEXT REFERENCES agents(name);",
    ],
};

/// A version without its text: a row of `daffy def log`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionMeta {
    /// An agent, or a subagent `<agent>/<name>`.
    pub agent: ChildPath,
    /// 1, 2, 3, ... per agent, no gaps.
    pub version: u64,
    /// Of the text.
    pub sha256: Hash,
    pub saved_at: Timestamp,
    /// `operator`, a dashboard user, `revert`, or `agent:<parent>` (M7).
    pub saved_by: String,
    pub comment: String,
}

impl VersionMeta {
    /// The glossary version: `v<n> (sha256:<first 12 hex>)`.
    #[must_use]
    pub fn label(&self) -> String {
        format!("v{} (sha256:{})", self.version, &self.sha256.hex()[..12])
    }
}

/// One row of `definition_versions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    #[serde(flatten)]
    pub meta: VersionMeta,
    /// The full TOML, with `version = <n>`.
    pub text: String,
}

/// What a save did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// The new version, or the latest when the text equals it.
    pub version: Version,
    /// Whether a row was added.
    pub added: bool,
}

/// Kind `definition_saved`: a new row in `definition_versions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefinitionSaved {
    pub agent: ChildPath,
    pub version: u64,
}

impl FleetKind for DefinitionSaved {
    const KIND: &'static str = "definition_saved";
    const V: u32 = 1;
}

/// A failed definitions request. Each has a stable [`code`](DefError::code).
#[derive(Debug, thiserror::Error)]
pub enum DefError {
    /// No agent of this name in `agents`.
    #[error("no agent {agent}")]
    NoAgent { agent: ChildPath },
    /// The agent has no such version.
    #[error("agent {agent} has no version {version}")]
    NoVersion { agent: ChildPath, version: u64 },
    /// `add` of an agent that is in `agents`.
    #[error("agent {agent} exists")]
    Exists { agent: ChildPath },
    /// A save of a text made from version `base` after `latest` was saved.
    #[error("{agent} was saved as v{latest} since v{base}, the version you edited")]
    Stale { agent: ChildPath, base: u64, latest: u64 },
    /// The save checks failed; no row was added.
    #[error("the definition is not valid:\n{}", definition::render(.errors).trim_end())]
    Invalid { errors: Vec<FieldError> },
    #[error(transparent)]
    Fleet(#[from] FleetError),
}

impl From<rusqlite::Error> for DefError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Fleet(e.into())
    }
}

impl DefError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoAgent { .. } | Self::NoVersion { .. } => "not_found",
            Self::Exists { .. } | Self::Stale { .. } => "conflict",
            Self::Invalid { .. } => "invalid",
            Self::Fleet(e) => e.code(),
        }
    }

    /// What the operator can do about it.
    #[must_use]
    pub fn hint(&self) -> Option<String> {
        Some(match self {
            Self::NoAgent { agent } => {
                format!("add it on the fleet VM with 'daffy def add {agent} <file>'")
            }
            Self::NoVersion { agent, .. } => {
                format!("run 'daffy def log {agent}' for its versions")
            }
            Self::Exists { agent } => {
                format!("save a new version with 'daffy def push {agent} <file>'")
            }
            Self::Stale { base, latest, .. } => {
                format!(
                    "merge the changes from v{base} to v{latest} into your text, then save again"
                )
            }
            Self::Invalid { .. } => "fix each field above, then save again".into(),
            Self::Fleet(e) => return e.hint().map(str::to_owned),
        })
    }
}

#[cfg(test)]
mod child_tests;
#[cfg(test)]
mod tests;
