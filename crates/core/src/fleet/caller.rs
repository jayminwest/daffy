//! Who sent an agent request (`fleetd/model-proxy.md`, "Path"; decision P5).
//!
//! agentd reaches fleetd through the `fleetd` peer integration. The exe.dev
//! edge sets `X-Exedev-Source-Vm` to the real source VM and removes one that
//! a client sends, so the header is the caller and cannot be forged. A
//! request without it is a person, never an agent: every `/v1/…` path
//! refuses it. Whether the name is an agent in `agents` is the definitions
//! feature's check (`fleetd/definitions.md`), not this one.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The header the exe.dev edge sets on a peer request.
pub const SOURCE_VM: &str = "x-exedev-source-vm";

/// An agent's name, also its VM's name: `[a-z0-9-]+`
/// (`agentd/definition.md`, `name`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AgentName(String);

impl AgentName {
    /// Whether `name` can be an agent's name: one or more of `a-z`, `0-9`
    /// and `-`. The one place the rule lives.
    #[must_use]
    pub fn is_valid(name: &str) -> bool {
        !name.is_empty() && name.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    }

    /// `name` if it can be an agent's name.
    ///
    /// # Errors
    ///
    /// [`CallerError::NotAnAgent`] when it is empty or has a byte outside
    /// `a-z`, `0-9` and `-`.
    pub fn parse(name: &str) -> Result<Self, CallerError> {
        if Self::is_valid(name) {
            Ok(Self(name.to_owned()))
        } else {
            Err(CallerError::NotAnAgent { name: name.escape_debug().to_string() })
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AgentName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for AgentName {
    type Error = CallerError;

    fn try_from(s: String) -> Result<Self, CallerError> {
        Self::parse(&s)
    }
}

impl From<AgentName> for String {
    fn from(n: AgentName) -> Self {
        n.0
    }
}

/// Why a request has no agent caller.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallerError {
    /// No `X-Exedev-Source-Vm`, or an empty one: not a peer request.
    #[error("no X-Exedev-Source-Vm header: /v1/ answers agents only")]
    NoCaller,
    /// The source VM's name cannot be an agent's.
    #[error("VM {name:?} is not an agent")]
    NotAnAgent { name: String },
}

impl CallerError {
    /// Stable machine-readable code. Never rename one. fleetd answers
    /// `no_caller` with 401 and `not_found` with 404.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoCaller => "no_caller",
            Self::NotAnAgent { .. } => "not_found",
        }
    }

    /// What the caller can do about it.
    #[must_use]
    pub fn hint(&self) -> &'static str {
        match self {
            Self::NoCaller => {
                "call fleetd from an agent VM through the fleetd peer integration (agentd/vm.md)"
            }
            Self::NotAnAgent { .. } => {
                "only VMs named [a-z0-9-]+ can be agents; add the agent with daffy def (fleetd/definitions.md)"
            }
        }
    }
}

/// The caller of an agent request from the raw `X-Exedev-Source-Vm`
/// value(s): `None` when the header is absent. More than one value is not
/// a peer request either: the edge sets exactly one.
///
/// # Errors
///
/// [`CallerError::NoCaller`] for no value, an empty value, a value that is
/// not UTF-8 or more than one value; [`CallerError::NotAnAgent`] for a name
/// outside `[a-z0-9-]+`.
pub fn caller<'a>(mut values: impl Iterator<Item = &'a [u8]>) -> Result<AgentName, CallerError> {
    let (Some(raw), None) = (values.next(), values.next()) else {
        return Err(CallerError::NoCaller);
    };
    let name = std::str::from_utf8(raw).map_err(|_| CallerError::NoCaller)?.trim();
    if name.is_empty() {
        return Err(CallerError::NoCaller);
    }
    AgentName::parse(name)
}
