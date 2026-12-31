//! `Driver::ExeDev`: the migration-only driver over exe.dev's `/exec`
//! (`fleetd/self-hosted.md`, "`VmDriver` trait"). Durable supervision runs
//! `ssh <agent>` commands through `daffy-exe-api`; passes go through the
//! `daffy-exe-proc` integration's `ls --json` and `rm`.

use std::future::Future;

use daffy_core::fleet::supervision::status;
use daffy_core::fleet::vm_driver::{
    AgentVm, CommandOutput, PassSpec, PassUserData, PassVm, UnitAction, UnitState,
};
use daffy_core::procedure::vms;

use super::{DriverError, VmDriver, parse_systemctl_show, shell_quote};
use crate::exe_api::{ExeApi, ExecError, Exited, SUDO, SW};

/// The exe.dev driver: `ssh` commands through [`ExeApi`] for durable
/// agents, and the `daffy-exe-proc` integration for passes.
#[derive(Debug, Clone)]
pub struct ExeDevDriver {
    exe: ExeApi,
    fleet: String,
    proc_exe: Option<ExeApi>,
}

impl ExeDevDriver {
    /// A driver whose agent commands go through `exe` (the fleet VM's
    /// `daffy-exe-api` integration), for fleet `fleet`.
    #[must_use]
    pub fn new(exe: ExeApi, fleet: impl Into<String>) -> Self {
        Self { exe, fleet: fleet.into(), proc_exe: None }
    }

    /// The same driver with `proc_exe` (the `daffy-exe-proc` integration)
    /// for `list_passes` and `terminate_pass`.
    #[must_use]
    pub fn with_proc(mut self, proc_exe: ExeApi) -> Self {
        self.proc_exe = Some(proc_exe);
        self
    }

    fn proc(&self) -> Result<&ExeApi, DriverError> {
        self.proc_exe.as_ref().ok_or_else(|| {
            DriverError::Config("exe-dev passes need the daffy-exe-proc integration".into())
        })
    }

    async fn run_ssh(&self, agent: &str, command: &str) -> Result<Exited, DriverError> {
        let line = format!("ssh {} {command}", safe_name(agent)?);
        self.exe.run(&line).await.map_err(exec_error)
    }
}

impl VmDriver for ExeDevDriver {
    async fn list_agents(&self) -> Result<Vec<AgentVm>, DriverError> {
        let text = self.exe.exec("ls --json").await.map_err(exec_error)?;
        let vms_by_name = status::vms(&text).map_err(DriverError::Parse)?;
        Ok(vms_by_name
            .into_iter()
            .filter(|(name, _)| vms::parse_name(&self.fleet, name).is_none())
            .filter(|(name, _)| !is_any_pass_name(name))
            .map(|(name, state)| AgentVm { instance_id: name.clone(), name, state })
            .collect())
    }

    async fn unit_status(&self, agent: &str, unit: &str) -> Result<UnitState, DriverError> {
        let quoted = shell_quote(unit);
        let command =
            format!("{SW}/systemctl show {quoted} -p ActiveState,SubState,Result,NRestarts");
        let ended = self.run_ssh(agent, &command).await?;
        if ended.code != 0 {
            return Err(DriverError::Command { code: ended.code, stderr: ended.stderr });
        }
        Ok(parse_systemctl_show(&ended.stdout))
    }

    async fn unit_action(
        &self,
        agent: &str,
        unit: &str,
        action: UnitAction,
    ) -> Result<(), DriverError> {
        let verb = action.as_str();
        let quoted = shell_quote(unit);
        let command = format!("{SUDO} -n {SW}/systemctl {verb} {quoted}");
        let ended = self.run_ssh(agent, &command).await?;
        if ended.code == 0 {
            Ok(())
        } else {
            Err(DriverError::Command { code: ended.code, stderr: ended.stderr })
        }
    }

    async fn journal_tail(
        &self,
        agent: &str,
        unit: &str,
        lines: u32,
    ) -> Result<String, DriverError> {
        let quoted = shell_quote(unit);
        let command = format!("{SW}/journalctl -u {quoted} -n {lines} -o cat");
        let ended = self.run_ssh(agent, &command).await?;
        if ended.code != 0 {
            return Err(DriverError::Command { code: ended.code, stderr: ended.stderr });
        }
        Ok(ended.stdout)
    }

    async fn files_command(
        &self,
        agent: &str,
        args: &[String],
    ) -> Result<CommandOutput, DriverError> {
        let mut command = format!("{SUDO} -n -u agent {SW}/daffy files");
        for item in args {
            command.push(' ');
            command.push_str(&shell_quote(item));
        }
        let ended = self.run_ssh(agent, &command).await?;
        Ok(CommandOutput { code: ended.code, stdout: ended.stdout, stderr: ended.stderr })
    }

    fn launch_pass(
        &self,
        _spec: &PassSpec,
        _user_data: &PassUserData,
    ) -> impl Future<Output = Result<PassVm, DriverError>> + Send {
        std::future::ready(Err(DriverError::Refused(
            "exe-dev pass launch uses ExeApi command builder via procedure_vms".into(),
        )))
    }

    async fn list_passes(&self) -> Result<Vec<PassVm>, DriverError> {
        let text = self.proc()?.exec("ls --json").await.map_err(exec_error)?;
        let listed = vms::listed(&text).map_err(DriverError::Parse)?;
        let vms_by_name = status::vms(&text).unwrap_or_default();
        Ok(listed
            .into_iter()
            .filter(vms::Listed::tagged)
            .filter(|vm| vms::parse_name(&self.fleet, &vm.name).is_some())
            .map(|vm| {
                let state = vms_by_name.get(&vm.name).cloned().unwrap_or_default();
                let tags = vm.tags.iter().map(|label| (label.clone(), String::new())).collect();
                PassVm { machine: vm.name.clone(), instance_id: vm.name, state, tags }
            })
            .collect())
    }

    async fn terminate_pass(&self, instance_id: &str) -> Result<(), DriverError> {
        let name = safe_name(instance_id)?;
        if vms::parse_name(&self.fleet, name).is_none() {
            return Err(DriverError::Refused(format!(
                "refusing to terminate {name:?}: not a pass VM of fleet {}",
                self.fleet
            )));
        }
        self.proc()?.exec(&vms::rm_command(name)).await.map_err(exec_error)?;
        Ok(())
    }
}

/// Whether `name` has any fleet's pass-VM shape (`<fleet>-r<digits>-pass<digits>`),
/// so `list_agents` drops other fleets' pass VMs without hiding exe.dev agent
/// VMs (which are named `<agent>`, not `<fleet>-<agent>`).
fn is_any_pass_name(name: &str) -> bool {
    let Some((prefix, pass)) = name.rsplit_once("-pass") else {
        return false;
    };
    let Some((fleet, run)) = prefix.rsplit_once("-r") else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    !fleet.is_empty() && digits(run) && digits(pass)
}

/// A VM name safe for exe.dev's `ssh` and `rm`: non-empty ASCII letters,
/// digits, `-` and `_`, starting with a letter or digit so it is never an
/// option.
fn safe_name(name: &str) -> Result<&str, DriverError> {
    let ok = name.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if ok { Ok(name) } else { Err(DriverError::Refused(format!("unsafe VM name {name:?}"))) }
}

fn exec_error(error: ExecError) -> DriverError {
    match error {
        ExecError::Api(message) => DriverError::Transport(message),
        ExecError::Exit { code, stderr } => DriverError::Command { code, stderr },
    }
}
