//! [`Units`]: the service manager behind background jobs, subsessions and
//! subagents
//! (`agentd/vm.md`, "How a tool runs as `agent`"). agentd gives systemd;
//! tests give [`FakeUnits`](super::FakeUnits).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use crate::definition;
use crate::tools::ToolUser;

/// One job to start: what [`Units::start`] runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// `daffy-bg-<step_id>`.
    pub name: String,
    /// The `bash -c` command.
    pub command: String,
    /// `tools.workdir`.
    pub workdir: PathBuf,
    /// The job's environment: a foreground `bash`'s
    /// ([`tool_env::of_job`](crate::tools::tool_env::of_job)).
    pub env: BTreeMap<OsString, OsString>,
    /// Who runs it (`agentd/vm.md`).
    pub user: ToolUser,
    /// `<data>/bg/<step_id>/job`: where agentd writes the job for the root
    /// helper, with a tool user.
    pub job: PathBuf,
    /// The command's stdout and stderr, in the order it wrote them.
    pub output: PathBuf,
    /// The exit code and a newline, written after the command exits.
    pub exit_code: PathBuf,
    /// `tools.background.*`: `RuntimeMaxSec`, `MemoryMax`, `CPUQuota`.
    pub limits: definition::Background,
}

/// One subsession to start: what [`Units::start_subsession`] runs
/// (`core/children.md`, "Subsession"). Its job file is in `data`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubUnit {
    /// `daffy-sub-[<name>-]<step_id>`. The part after `daffy-sub-` is the
    /// instance of the root helper `daffy-sub-start@`.
    pub name: String,
    /// `<data>/sub/<step_id>/`: its data directory, with its job file.
    pub data: PathBuf,
    /// Who runs its tools.
    pub user: ToolUser,
    /// fleetd's URL (`--fleetd`), when agentd itself starts the unit (no
    /// tool user). With one, the root helper's arguments give it.
    pub fleetd: Option<String>,
    /// `--machine-key` for the subsession agentd (`fleetd/self-hosted.md`).
    pub machine_key: Option<PathBuf>,
    /// `--machine-name` for the subsession agentd.
    pub machine_name: Option<String>,
}

/// How a job unit that failed ended, as the manager keeps it until the
/// job's files are removed (systemd's `Result=`, `ExecMainCode=` and
/// `ExecMainStatus=`): the record of a job that wrote no exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// `Result=`: `oom-kill`, `signal`, `timeout`, `exit-code`, ...
    pub result: String,
    /// How the unit's main process (the wrapper) ended, if it ran.
    pub main: Option<MainEnd>,
}

/// How a unit's main process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainEnd {
    /// It exited with this status.
    Exited(i32),
    /// This signal killed it.
    Signal(i32),
}

/// Whether a unit runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitState {
    /// Loaded and not ended (also when frozen).
    Running,
    /// Ended, or never started.
    Gone,
}

/// The service manager that runs background jobs and subsessions. Each
/// call names a unit by its full name ([`unit_name`](super::unit_name),
/// `daffy-sub-…`).
pub trait Units: Send + Sync + std::fmt::Debug {
    /// Starts `unit`. Returns once the unit runs.
    ///
    /// # Errors
    ///
    /// The unit cannot start, or one with the name exists.
    fn start(&self, unit: &Unit) -> std::io::Result<()>;

    /// Starts the subsession `unit`: `agentd subsession --data <data>`.
    /// Returns once the unit runs.
    ///
    /// # Errors
    ///
    /// The unit cannot start, or one with the name exists.
    fn start_subsession(&self, unit: &SubUnit) -> std::io::Result<()>;

    /// Starts the unit of subagent `name`, `daffy-child@<name>.service`
    /// (`agentd/vm.md`, "Units"): its agentd on `<data>/children/<name>`.
    /// Returns once the unit runs; a unit that runs already is a success.
    ///
    /// # Errors
    ///
    /// The unit cannot start.
    fn start_subagent(&self, name: &str, user: ToolUser) -> std::io::Result<()>;

    /// Whether the unit `name` runs.
    ///
    /// # Errors
    ///
    /// The manager cannot tell.
    fn state(&self, name: &str, user: ToolUser) -> std::io::Result<UnitState>;

    /// How the job unit `name` failed, while the manager keeps its record:
    /// `None` for a unit that runs, ended well or is not loaded.
    ///
    /// # Errors
    ///
    /// The manager cannot tell.
    fn outcome(&self, name: &str, user: ToolUser) -> std::io::Result<Option<Outcome>>;

    /// Freezes the unit `name` (a pause), or thaws it (a resume).
    ///
    /// # Errors
    ///
    /// The manager refuses.
    fn hold(&self, name: &str, user: ToolUser, frozen: bool) -> std::io::Result<()>;

    /// Stops the unit `name` and returns once it is gone. A unit that is
    /// gone already is a success.
    ///
    /// # Errors
    ///
    /// The manager refuses.
    fn stop(&self, name: &str, user: ToolUser) -> std::io::Result<()>;

    /// Removes the output directory of the ended unit `name` when agentd
    /// cannot (with a tool user it is root's). Called only once the job's
    /// item is in the log, or once its start failed (or its start step
    /// completed without `Ok`) and no unit runs, and only when that
    /// directory is not agentd's own job directory.
    ///
    /// # Errors
    ///
    /// The manager refuses, or the directory stays.
    fn discard(&self, name: &str, user: ToolUser) -> std::io::Result<()>;
}
