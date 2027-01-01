//! Host-agnostic VM driver (`fleetd/self-hosted.md`, "`VmDriver` trait"):
//! durable supervision (`list_agents`, `unit_status`, `unit_action`,
//! `journal_tail`, `files_command`) and ephemeral passes (`launch_pass`,
//! `list_passes`, `terminate_pass`) over [`Driver::ExeDev`] (migration
//! only) or [`Driver::Aws`].

pub mod agent_pool;
pub mod aws;
pub mod aws_creds;
pub mod aws_launch;
pub mod aws_sigv4;
pub mod aws_ssm;
pub mod aws_xml;
pub mod exe_dev;
pub mod settings;

use std::fmt;
use std::future::Future;

use daffy_core::fleet::vm_driver::{
    AgentVm, CommandOutput, PassSpec, PassUserData, PassVm, UnitAction, UnitState,
};

use self::aws::AwsDriver;
use self::exe_dev::ExeDevDriver;

/// Provider error codes that mean the request was refused or the resource is
/// missing, not that the provider is down.
const NON_OUTAGE_CODES: &[&str] = &[
    "InvalidInstanceID.NotFound",
    "AgentNotFound",
    "AgentStopped",
    "AccessDenied",
    "UnauthorizedOperation",
    "InvalidClientTokenId",
    "ExpiredToken",
    "ExpiredTokenException",
    "ValidationError",
];

/// Why a [`VmDriver`] operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverError {
    /// The provider could not be reached or dropped the connection.
    Transport(String),
    /// The provider API answered an error.
    Api {
        /// Provider error code (for example `InvalidInstanceID.NotFound`).
        code: String,
        /// Provider error message.
        message: String,
    },
    /// The driver refused the request (invariant 6: never terminate a
    /// non-pass instance).
    Refused(String),
    /// A provider response could not be parsed.
    Parse(String),
    /// The driver is misconfigured or the request is invalid.
    Config(String),
    /// A remote command exited non-zero.
    Command {
        /// Process exit code.
        code: i64,
        /// Captured standard error.
        stderr: String,
    },
    /// The operation did not finish in time.
    Timeout(String),
}

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(message) => write!(f, "transport error: {message}"),
            Self::Api { code, message } => write!(f, "{code}: {message}"),
            Self::Refused(message) => write!(f, "refused: {message}"),
            Self::Parse(message) => write!(f, "parse error: {message}"),
            Self::Config(message) => write!(f, "config error: {message}"),
            Self::Command { code, stderr } if stderr.is_empty() => {
                write!(f, "command exited {code}")
            }
            Self::Command { code, stderr } => write!(f, "command exited {code}: {stderr}"),
            Self::Timeout(message) => write!(f, "timed out: {message}"),
        }
    }
}

impl std::error::Error for DriverError {}

impl DriverError {
    /// Whether the provider could not answer or refused the call: an outage
    /// (`exe_api_down` or `exe_proc_down`), unlike a command that ran and
    /// failed, a missing resource, or a refused or invalid request.
    #[must_use]
    pub fn is_outage(&self) -> bool {
        match self {
            Self::Transport(_) | Self::Timeout(_) | Self::Parse(_) => true,
            Self::Api { code, .. } => !NON_OUTAGE_CODES.contains(&code.as_str()),
            Self::Command { .. } | Self::Refused(_) | Self::Config(_) => false,
        }
    }
}

/// Which [`VmDriver`] implementation a [`Driver`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverKind {
    /// exe.dev (migration only).
    ExeDev,
    /// AWS EC2 and SSM.
    Aws,
}

/// The host-agnostic operations on a fleet's VMs (`fleetd/self-hosted.md`).
pub trait VmDriver: Send + Sync {
    /// Every durable agent VM of the fleet, with its state and instance id.
    fn list_agents(&self) -> impl Future<Output = Result<Vec<AgentVm>, DriverError>> + Send;

    /// The systemd unit state of `unit` on `agent`.
    fn unit_status(
        &self,
        agent: &str,
        unit: &str,
    ) -> impl Future<Output = Result<UnitState, DriverError>> + Send;

    /// Starts or stops `unit` on `agent`.
    fn unit_action(
        &self,
        agent: &str,
        unit: &str,
        action: UnitAction,
    ) -> impl Future<Output = Result<(), DriverError>> + Send;

    /// The last `lines` journal lines of `unit` on `agent`.
    fn journal_tail(
        &self,
        agent: &str,
        unit: &str,
        lines: u32,
    ) -> impl Future<Output = Result<String, DriverError>> + Send;

    /// Runs `daffy files <args>` on `agent`.
    fn files_command(
        &self,
        agent: &str,
        args: &[String],
    ) -> impl Future<Output = Result<CommandOutput, DriverError>> + Send;

    /// Launches an ephemeral pass VM.
    fn launch_pass(
        &self,
        spec: &PassSpec,
        user_data: &PassUserData,
    ) -> impl Future<Output = Result<PassVm, DriverError>> + Send;

    /// Every ephemeral pass VM of the fleet.
    fn list_passes(&self) -> impl Future<Output = Result<Vec<PassVm>, DriverError>> + Send;

    /// Terminates the pass VM `instance_id`; refuses a non-pass instance.
    fn terminate_pass(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<(), DriverError>> + Send;
}

/// The configured VM driver (`fleetd/self-hosted.md`).
#[derive(Debug, Clone)]
pub enum Driver {
    /// exe.dev (migration only).
    ExeDev(ExeDevDriver),
    /// AWS EC2 and SSM.
    Aws(AwsDriver),
}

impl Driver {
    /// Which driver this is.
    #[must_use]
    pub const fn kind(&self) -> DriverKind {
        match self {
            Self::ExeDev(_) => DriverKind::ExeDev,
            Self::Aws(_) => DriverKind::Aws,
        }
    }
}

impl VmDriver for Driver {
    async fn list_agents(&self) -> Result<Vec<AgentVm>, DriverError> {
        match self {
            Self::ExeDev(driver) => driver.list_agents().await,
            Self::Aws(driver) => driver.list_agents().await,
        }
    }

    async fn unit_status(&self, agent: &str, unit: &str) -> Result<UnitState, DriverError> {
        match self {
            Self::ExeDev(driver) => driver.unit_status(agent, unit).await,
            Self::Aws(driver) => driver.unit_status(agent, unit).await,
        }
    }

    async fn unit_action(
        &self,
        agent: &str,
        unit: &str,
        action: UnitAction,
    ) -> Result<(), DriverError> {
        match self {
            Self::ExeDev(driver) => driver.unit_action(agent, unit, action).await,
            Self::Aws(driver) => driver.unit_action(agent, unit, action).await,
        }
    }

    async fn journal_tail(
        &self,
        agent: &str,
        unit: &str,
        lines: u32,
    ) -> Result<String, DriverError> {
        match self {
            Self::ExeDev(driver) => driver.journal_tail(agent, unit, lines).await,
            Self::Aws(driver) => driver.journal_tail(agent, unit, lines).await,
        }
    }

    async fn files_command(
        &self,
        agent: &str,
        args: &[String],
    ) -> Result<CommandOutput, DriverError> {
        match self {
            Self::ExeDev(driver) => driver.files_command(agent, args).await,
            Self::Aws(driver) => driver.files_command(agent, args).await,
        }
    }

    async fn launch_pass(
        &self,
        spec: &PassSpec,
        user_data: &PassUserData,
    ) -> Result<PassVm, DriverError> {
        match self {
            Self::ExeDev(driver) => driver.launch_pass(spec, user_data).await,
            Self::Aws(driver) => driver.launch_pass(spec, user_data).await,
        }
    }

    async fn list_passes(&self) -> Result<Vec<PassVm>, DriverError> {
        match self {
            Self::ExeDev(driver) => driver.list_passes().await,
            Self::Aws(driver) => driver.list_passes().await,
        }
    }

    async fn terminate_pass(&self, instance_id: &str) -> Result<(), DriverError> {
        match self {
            Self::ExeDev(driver) => driver.terminate_pass(instance_id).await,
            Self::Aws(driver) => driver.terminate_pass(instance_id).await,
        }
    }
}

/// `arg` as one POSIX shell word: single-quoted, with `'` written `'\''`.
#[must_use]
pub fn shell_quote(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Parses `systemctl show` output: `ActiveState=`, `SubState=`,
/// `NRestarts=` and `Result=`. A missing key is empty or `None`.
#[must_use]
pub fn parse_systemctl_show(stdout: &str) -> UnitState {
    let mut active = String::new();
    let mut sub = String::new();
    let mut restarts = None;
    let mut result = None;
    for line in stdout.lines() {
        let Some((key, value)) = line.trim().split_once('=') else { continue };
        match key {
            "ActiveState" => value.clone_into(&mut active),
            "SubState" => value.clone_into(&mut sub),
            "NRestarts" => restarts = value.trim().parse::<u32>().ok(),
            "Result" => result = if value.is_empty() { None } else { Some(value.to_owned()) },
            _ => {}
        }
    }
    UnitState { active, sub, restarts, result }
}

#[cfg(test)]
mod tests;
