//! Host-agnostic `VmDriver` data types, AWS instance tag rules, and the
//! ephemeral pass `user_data` schema (v1) (`fleetd/self-hosted.md`,
//! "`VmDriver` trait", "AWS driver contract (`Driver::Aws`)", and "Ephemeral
//! pass `user_data` schema (v1)").
//!
//! Pure: no cloud SDK or network IO. `fleetd::vm_driver` implements the
//! trait for `exe-dev` and `aws`; `agentd::machine_auth` reads
//! [`PassUserData`] during pass bootstrap.

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The schema version of [`PassUserData`].
pub const USER_DATA_SCHEMA: u32 = 1;

/// Maximum UTF-8 byte length of EC2 `user_data` (16 KiB).
pub const USER_DATA_MAX_BYTES: usize = 16_384;

/// Default EC2 instance type for ephemeral procedure passes.
pub const DEFAULT_PASS_INSTANCE_TYPE: &str = "t4g.small";

/// AWS tag key identifying the fleet.
pub const TAG_FLEET: &str = "daffy:fleet";
/// AWS tag key identifying the instance role (`agent` or `pass`).
pub const TAG_ROLE: &str = "daffy:role";
/// AWS tag key identifying a durable agent name.
pub const TAG_AGENT: &str = "daffy:agent";
/// AWS tag key identifying a procedure run id.
pub const TAG_RUN: &str = "daffy:run";
/// AWS tag key identifying a procedure pass number.
pub const TAG_PASS: &str = "daffy:pass";
/// AWS display name tag.
pub const TAG_NAME: &str = "Name";

/// Value of [`TAG_ROLE`] for durable agent VMs.
pub const ROLE_AGENT: &str = "agent";
/// Value of [`TAG_ROLE`] for ephemeral procedure pass VMs.
pub const ROLE_PASS: &str = "pass";

/// The EC2 `Name` tag for a durable agent instance.
#[must_use]
pub fn agent_instance_name(fleet: &str, agent: &str) -> String {
    format!("{fleet}-{agent}")
}

/// The EC2 `Name` tag for an ephemeral pass instance.
#[must_use]
pub fn pass_instance_name(fleet: &str, run_id: u64, pass: u32) -> String {
    format!("{fleet}-r{run_id}-pass{pass}")
}

/// Required EC2 tags for a durable agent instance.
#[must_use]
pub fn agent_tags(fleet: &str, agent: &str) -> Vec<(String, String)> {
    vec![
        (TAG_FLEET.to_owned(), fleet.to_owned()),
        (TAG_ROLE.to_owned(), ROLE_AGENT.to_owned()),
        (TAG_AGENT.to_owned(), agent.to_owned()),
        (TAG_NAME.to_owned(), agent_instance_name(fleet, agent)),
    ]
}

/// Required EC2 tags for an ephemeral pass instance.
#[must_use]
pub fn pass_tags(fleet: &str, run_id: u64, pass: u32) -> Vec<(String, String)> {
    vec![
        (TAG_FLEET.to_owned(), fleet.to_owned()),
        (TAG_ROLE.to_owned(), ROLE_PASS.to_owned()),
        (TAG_RUN.to_owned(), run_id.to_string()),
        (TAG_PASS.to_owned(), pass.to_string()),
        (TAG_NAME.to_owned(), pass_instance_name(fleet, run_id, pass)),
    ]
}

/// Invariant 6 (`fleetd/self-hosted.md`): returns `true` only when `tags`
/// carries both `daffy:fleet = <fleet>` and `daffy:role = pass`.
#[must_use]
pub fn is_terminatable_pass(fleet: &str, tags: &[(String, String)]) -> bool {
    let has_fleet = tags.iter().any(|(k, v)| k == TAG_FLEET && v == fleet);
    let has_pass_role = tags.iter().any(|(k, v)| k == TAG_ROLE && v == ROLE_PASS);
    has_fleet && has_pass_role
}

/// A durable agent VM returned by `VmDriver::list_agents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentVm {
    /// Logical agent name (for example `agent-a`).
    pub name: String,
    /// Provider-reported lifecycle state (for example `running`, `stopped`).
    pub state: String,
    /// Provider instance identifier (for example an EC2 instance id or VM name).
    pub instance_id: String,
}

/// A systemd unit action supported on durable agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnitAction {
    /// Start the unit.
    Start,
    /// Stop the unit.
    Stop,
}

impl UnitAction {
    /// Lowercase action verb (`start` or `stop`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
}

/// Observed state of a systemd unit on a durable agent VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitState {
    /// `ActiveState` (for example `active`, `inactive`, `failed`).
    pub active: String,
    /// `SubState` (for example `running`, `dead`, `auto-restart`).
    pub sub: String,
    /// `NRestarts` counter, when reported.
    pub restarts: Option<u32>,
    /// Last exit status / result text, when reported.
    pub result: Option<String>,
}

/// Output of a remote command run on a durable agent VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// Process exit code.
    pub code: i64,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error (clipped by the driver).
    pub stderr: String,
}

/// Cloud-agnostic specification for launching an ephemeral pass VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassSpec {
    /// Logical machine name (`<fleet>-r<run_id>-pass<pass>`).
    pub machine: String,
    /// Procedure run id.
    pub run_id: u64,
    /// Pass number within the run (1-based).
    pub pass: u32,
    /// Logical size key mapped inside driver configuration (empty uses default).
    pub size: Option<String>,
}

/// An ephemeral pass VM returned by `VmDriver::launch_pass` / `list_passes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassVm {
    /// Logical machine name (`<fleet>-r<run_id>-pass<pass>`).
    pub machine: String,
    /// Provider instance identifier.
    pub instance_id: String,
    /// Provider-reported lifecycle state.
    pub state: String,
    /// Instance tags as reported by the provider.
    pub tags: Vec<(String, String)>,
}

/// Why a [`PassUserData`] value failed validation or serialization.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum UserDataError {
    /// The serialized payload exceeds [`USER_DATA_MAX_BYTES`].
    #[error("pass user_data is {len} bytes (max {USER_DATA_MAX_BYTES})")]
    TooLarge { len: usize },
    /// JSON parsing or serialization failed.
    #[error("invalid pass user_data JSON: {0}")]
    Json(String),
    /// Unsupported schema version.
    #[error("unsupported pass user_data schema {found} (expected {USER_DATA_SCHEMA})")]
    Schema { found: u32 },
    /// Role is not `pass`.
    #[error("invalid pass user_data role {found:?} (expected {ROLE_PASS:?})")]
    Role { found: String },
    /// A required field is missing, empty, or malformed.
    #[error("invalid pass user_data field {field}: {reason}")]
    Field { field: &'static str, reason: &'static str },
}

/// Ephemeral pass `user_data` payload (schema v1, `fleetd/self-hosted.md`).
///
/// Contains only the single-use `join_token` — never model, GitHub, or cloud
/// credentials. Its [`fmt::Debug`] implementation redacts `join_token`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassUserData {
    /// Schema version (`1`).
    pub schema: u32,
    /// Logical fleet name.
    pub fleet: String,
    /// Machine name (`<fleet>-r<run_id>-pass<pass>`).
    pub machine: String,
    /// Role (`"pass"`).
    pub role: String,
    /// Procedure run id.
    pub run_id: u64,
    /// Pass number within the run.
    pub pass: u32,
    /// Private `:8081` base URL of `fleetd`.
    pub fleetd_url: String,
    /// Single-use enrollment join token.
    pub join_token: String,
    /// Join-token expiry timestamp in Unix seconds.
    pub join_expires_at: i64,
    /// Release tag (`build-<sha12>`).
    pub release_tag: String,
}

impl fmt::Debug for PassUserData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PassUserData")
            .field("schema", &self.schema)
            .field("fleet", &self.fleet)
            .field("machine", &self.machine)
            .field("role", &self.role)
            .field("run_id", &self.run_id)
            .field("pass", &self.pass)
            .field("fleetd_url", &self.fleetd_url)
            .field("join_token", &"<redacted>")
            .field("join_expires_at", &self.join_expires_at)
            .field("release_tag", &self.release_tag)
            .finish()
    }
}

impl PassUserData {
    /// Validates every field against the v1 contract.
    ///
    /// # Errors
    ///
    /// Returns [`UserDataError`] when schema, role, URL, or required fields
    /// are invalid.
    pub fn validate(&self) -> Result<(), UserDataError> {
        if self.schema != USER_DATA_SCHEMA {
            return Err(UserDataError::Schema { found: self.schema });
        }
        if self.role != ROLE_PASS {
            return Err(UserDataError::Role { found: self.role.clone() });
        }
        check_non_empty("fleet", &self.fleet)?;
        check_non_empty("machine", &self.machine)?;
        check_non_empty("join_token", &self.join_token)?;
        check_non_empty("release_tag", &self.release_tag)?;
        if self.run_id == 0 {
            return Err(UserDataError::Field { field: "run_id", reason: "must be > 0" });
        }
        if self.pass == 0 {
            return Err(UserDataError::Field { field: "pass", reason: "must be > 0" });
        }
        if self.join_expires_at <= 0 {
            return Err(UserDataError::Field { field: "join_expires_at", reason: "must be > 0" });
        }
        check_fleetd_url(&self.fleetd_url)
    }

    /// Validates and serializes to UTF-8 JSON within [`USER_DATA_MAX_BYTES`].
    ///
    /// # Errors
    ///
    /// Returns [`UserDataError`] on invalid fields, JSON failure, or payloads
    /// exceeding 16 KiB.
    pub fn to_json(&self) -> Result<String, UserDataError> {
        self.validate()?;
        let json = serde_json::to_string(self).map_err(|e| UserDataError::Json(e.to_string()))?;
        if json.len() > USER_DATA_MAX_BYTES {
            return Err(UserDataError::TooLarge { len: json.len() });
        }
        Ok(json)
    }

    /// Parses and validates a UTF-8 JSON v1 payload within
    /// [`USER_DATA_MAX_BYTES`].
    ///
    /// # Errors
    ///
    /// Returns [`UserDataError`] when oversized, malformed JSON, or invalid.
    pub fn from_json(text: &str) -> Result<Self, UserDataError> {
        if text.len() > USER_DATA_MAX_BYTES {
            return Err(UserDataError::TooLarge { len: text.len() });
        }
        let parsed: Self =
            serde_json::from_str(text).map_err(|e| UserDataError::Json(e.to_string()))?;
        parsed.validate()?;
        Ok(parsed)
    }

    /// Clears the in-memory `join_token` string after enrollment completes.
    pub fn clear_join_token(&mut self) {
        self.join_token.clear();
        self.join_token.shrink_to(0);
    }
}

fn check_non_empty(field: &'static str, value: &str) -> Result<(), UserDataError> {
    if value.trim().is_empty() {
        Err(UserDataError::Field { field, reason: "must not be empty" })
    } else {
        Ok(())
    }
}

fn check_fleetd_url(url: &str) -> Result<(), UserDataError> {
    let parsed = reqwest::Url::parse(url).map_err(|_| UserDataError::Field {
        field: "fleetd_url",
        reason: "must be a valid URL",
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(UserDataError::Field {
            field: "fleetd_url",
            reason: "scheme must be http or https",
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(UserDataError::Field {
            field: "fleetd_url",
            reason: "must not contain userinfo",
        });
    }
    if parsed.host_str().is_none() {
        return Err(UserDataError::Field { field: "fleetd_url", reason: "must have a host" });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
