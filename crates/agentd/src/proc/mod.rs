//! `agentd proc` (`core/procedure.md`, "The runner"; `fleetd/procedures.md`,
//! "Run VMs"): the runner of one pass of a procedure run on its VM, and
//! `agentd proc-call`, one `agent()` call of it. A thin loop around the
//! script's child and fleetd: the journal and the call logs in fleetd are
//! the run's state, never the VM's disk (K4).

pub mod call;
pub mod fleet;
pub mod runner;

use std::path::PathBuf;
use std::sync::Arc;

use daffy_core::procedure::wire::RunEnd;
use daffy_core::tools::ToolUser;

pub use call::{AgentCall, Calls, Processes};
pub use fleet::{Failure, Fleet, Http};
pub use runner::{Passed, pass};

use crate::codemode::Launch;
use crate::machine_auth::MachineSigner;
use crate::machine_auth::cli::MachineArgs;

/// The argument that runs the runner (`agentd proc`).
pub const COMMAND: &str = "proc";

/// Where the calls' data directories go on a run's VM: a new disk per pass.
pub const ROOT: &str = "/var/lib/daffy-proc";

/// `agentd proc --fleetd <url>`: one pass to its end. Exit 0 once the run's
/// end is reported or fleetd stopped the pass; 1 when it could not start.
///
/// # Errors
///
/// The pass could not start, as text.
pub fn serve(
    fleetd: &str,
    tool_user: Option<String>,
    user: ToolUser,
    root: PathBuf,
    launch: &Launch,
    machine: &MachineArgs,
    signer: Option<MachineSigner>,
) -> Result<String, String> {
    let fleet: Arc<dyn Fleet> = Arc::new(
        Http::new(fleetd)
            .map_err(|e| format!("cannot start the HTTP runtime: {e}"))?
            .with_signer(signer.clone()),
    );
    let program =
        std::env::current_exe().map_err(|e| format!("cannot find agentd's own binary: {e}"))?;
    let mut processes = Processes::new(program, root);
    processes.fleetd = Some(fleetd.to_owned());
    processes.tool_user = tool_user;
    processes.user = user;
    processes.machine = machine.clone();
    processes.signer = signer;
    #[cfg(feature = "failpoints")]
    {
        processes.failpoint = std::sync::Mutex::new(std::env::var(call::CALL_FAILPOINT_VAR).ok());
    }
    let calls: Arc<dyn Calls> = Arc::new(processes);
    Ok(match pass(&fleet, &calls, launch)? {
        Passed::Ended(RunEnd::Ok { .. }) => "the run succeeded".into(),
        Passed::Ended(RunEnd::Error { error }) => {
            format!("the run failed: {}: {}", error.code, error.message)
        }
        Passed::Ended(RunEnd::Lost { lost }) => format!("the pass is lost: {lost}"),
        Passed::Stopped(code) => format!("fleetd stopped the pass: {code}"),
    })
}
