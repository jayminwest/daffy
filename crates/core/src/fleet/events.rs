//! fleetd's log, `fleet_events` (`fleetd/supervision.md`, "fleetd's log"):
//! append-only, one row per operator action and per fleetd decision that
//! changes what an agent may do.
//!
//! A kind is a payload type that implements [`FleetKind`], in the file of
//! the feature that appends it. A payload change bumps `V`; rows are never
//! rewritten, so a reader of an old `v` keeps its old type.

use std::fmt;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::{AgentName, FleetError, Result};
use crate::{Seq, Timestamp};

/// The payload of one `fleet_events` kind. Payloads follow the wire
/// encoding of `core/log.md` ([`crate::wire`]).
pub trait FleetKind: Serialize + DeserializeOwned {
    /// The `kind` column. Never rename one.
    const KIND: &'static str;
    /// The `v` column: the payload version.
    const V: u32;
}

/// Who did it: the `actor` column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Actor {
    /// The operator, through `daffy` on the fleet VM.
    Operator,
    /// fleetd's own decision.
    Fleetd,
    /// An agent's request.
    Agent(AgentName),
    /// An operator on the dashboard: their email, or their exe.dev user id
    /// if the email is empty (`fleetd/auth.md`, "Actor").
    Dashboard(String),
}

impl fmt::Display for Actor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Operator => f.write_str("operator"),
            Self::Fleetd => f.write_str("fleetd"),
            Self::Agent(name) => write!(f, "agent:{name}"),
            Self::Dashboard(who) => write!(f, "dashboard:{who}"),
        }
    }
}

/// One `fleet_events` row, payload not yet decoded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetEvent {
    pub seq: Seq,
    pub ts: Timestamp,
    pub kind: String,
    pub v: u32,
    /// `operator`, `fleetd`, `agent:<name>` or `dashboard:<who>` ([`Actor`]).
    pub actor: String,
    /// The agent it is about, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The payload JSON.
    pub payload: String,
}

impl FleetEvent {
    /// The payload as `K`, or `None` when the row is another kind or
    /// version.
    ///
    /// # Errors
    ///
    /// [`FleetError::Storage`] when a row of `K`'s kind and version does
    /// not decode.
    pub fn payload<K: FleetKind>(&self) -> Result<Option<K>> {
        if self.kind != K::KIND || self.v != K::V {
            return Ok(None);
        }
        serde_json::from_str(&self.payload).map(Some).map_err(|e| FleetError::Storage {
            detail: format!("fleet event {}: {} v{}: {e}", self.seq, self.kind, self.v),
        })
    }
}

/// Kind `fleetd_started`: start step 4.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetdStarted {
    /// Version and git commit.
    pub binary: String,
    /// Time since the last `fleet_events` row before this start; 0 on the
    /// first start.
    pub down_ms: u64,
}

impl FleetKind for FleetdStarted {
    const KIND: &'static str = "fleetd_started";
    const V: u32 = 1;
}

/// Kind `alert` (`fleetd/supervision.md`, "Alerts"): an alert fleetd
/// raised, its own or one from a replica's `alert_raised`. The agent it is
/// about is the row's `agent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alert {
    pub code: String,
    pub text: String,
    /// The replica's `alert_raised` seq, for an agent's alert.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<Seq>,
}

impl FleetKind for Alert {
    const KIND: &'static str = "alert";
    const V: u32 = 1;
}

/// Kind `command_queued` (`fleetd/supervision.md`, "Commands to agentd"):
/// a `commands` row for the row's `agent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandQueued {
    pub id: u64,
    /// `pause` or `resume`.
    pub op: String,
    pub reason: String,
}

impl FleetKind for CommandQueued {
    const KIND: &'static str = "command_queued";
    const V: u32 = 1;
}
