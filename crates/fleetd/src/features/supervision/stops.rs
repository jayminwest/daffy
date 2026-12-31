//! Kill and start one agent (`fleetd/dashboard.md`, "Kill and start"):
//! the rows of `daffy_core::fleet::supervision::{stop, start}`, and agentd
//! stopped or started through `daffy-exe-api`. Ops `fleet_stop` and
//! `fleet_start`; the dashboard calls [`stop`] and [`start`] too.
//!
//! - Kill: the hold and the stop rows first, so model calls are refused
//!   (the agent's and its descendants', M7) and a reboot leaves the agent
//!   paused, then `systemctl stop agentd` and its children's units. If
//!   `daffy-exe-api` fails, the hold still applies and the error says so;
//!   a second kill runs `systemctl stop` again.
//! - Start: `systemctl start agentd` first, then the rows go. If it fails,
//!   the agent stays stopped.

use daffy_core::control::ErrorBody;
use daffy_core::fleet::supervision::{self as sup, SupError};
use daffy_core::fleet::vm_driver::UnitAction;
use daffy_core::fleet::{Actor, AgentName};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Sup, watch};
use crate::blocking;
use crate::exe_api::{ExecError, SUDO, SW};
use crate::fleet::error_body;
use crate::vm_driver::{Driver, DriverKind, VmDriver as _};

/// The units of `agent`'s children (`agentd/vm.md`, "Units"): a kill stops
/// them with agentd (A13). A start starts agentd only, which starts its
/// subagents again; a subsession that the kill stopped is lost (A5).
const CHILDREN: &str = "'daffy-child@*' 'daffy-sub-*'";

/// The command that stops or starts `agent`'s agentd (`verb` is `stop` or
/// `start`); a stop names its children's units too.
fn systemctl(agent: &str, verb: &str) -> String {
    let children = if verb == "stop" { format!(" {CHILDREN}") } else { String::new() };
    format!("ssh {agent} {SUDO} -n {SW}/systemctl {verb} agentd{children}")
}

pub(super) fn sup_body(e: &SupError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint())
}

#[derive(Deserialize)]
struct Args {
    agent: String,
    #[serde(default)]
    reason: Option<String>,
}

/// `fleet_stop {agent, reason}` → `{agent, stopped: true, changed}`.
pub(super) async fn stop_op(s: Sup, v: Value) -> Result<Value, ErrorBody> {
    let Args { agent: name, reason } = super::ops::args(v)?;
    let name = super::ops::agent(&name)?;
    let reason = reason.filter(|r| !r.trim().is_empty()).ok_or_else(|| {
        ErrorBody::new("invalid", "a kill needs a reason", Some("give --reason <text>".into()))
    })?;
    let changed = stop(&s, &name, &Actor::Operator, &reason).await?;
    Ok(json!({ "agent": name, "stopped": true, "changed": changed }))
}

/// `fleet_start {agent, reason}` → `{agent, stopped: false, changed}`.
pub(super) async fn start_op(s: Sup, v: Value) -> Result<Value, ErrorBody> {
    let Args { agent: name, reason } = super::ops::args(v)?;
    let name = super::ops::agent(&name)?;
    let reason = super::ops::reason_or(reason, "started by the operator");
    let changed = start(&s, &name, &Actor::Operator, &reason).await?;
    Ok(json!({ "agent": name, "stopped": false, "changed": changed }))
}

/// Kill agent: the rows, then `systemctl stop agentd`. `false` when it was
/// stopped already (agentd is stopped again all the same).
///
/// # Errors
///
/// `not_found`; `exe_api_down` or `error` when agentd may still run: the
/// hold applies.
pub(crate) async fn stop(
    s: &Sup,
    agent: &AgentName,
    by: &Actor,
    reason: &str,
) -> Result<bool, ErrorBody> {
    let (fleet, a, by2, why) = (s.fleet.clone(), agent.clone(), by.clone(), reason.to_owned());
    let changed = blocking(move || {
        let done =
            fleet.write(|db| Ok(sup::stop(db, &a, &by2, &why))).map_err(|e| error_body(&e))?;
        done.map_err(|e| sup_body(&e))
    })
    .await?;
    s.queued.notify_waiters();
    exec(s, agent, "stop").await.map_err(|e| {
        let error = format!("{agent} is held, but fleetd cannot stop its agentd: {e}");
        e.body(error, format!("its model calls are refused; run 'daffy fleet stop {agent}' again"))
    })?;
    Ok(changed)
}

/// Start agent: `systemctl start agentd`, then the rows go. `false` when
/// it was not stopped: nothing runs.
///
/// # Errors
///
/// `not_found`; `exe_api_down` or `error` when agentd did not start: it
/// stays stopped.
pub(crate) async fn start(
    s: &Sup,
    agent: &AgentName,
    by: &Actor,
    reason: &str,
) -> Result<bool, ErrorBody> {
    let (fleet, a) = (s.fleet.clone(), agent.clone());
    let is_stopped = blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        let known = daffy_core::fleet::definitions::is_agent(db.db(), &a)
            .map_err(|e| super::ops::def_body(&e))?;
        if !known {
            return Err(sup_body(&SupError::Def(
                daffy_core::fleet::definitions::DefError::NoAgent { agent: a.into() },
            )));
        }
        sup::stopped(db.db(), a.as_str()).map_err(|e| error_body(&e))
    })
    .await?;
    if is_stopped.is_none() {
        return Ok(false);
    }
    exec(s, agent, "start").await.map_err(|e| {
        let error = format!("{agent} stays stopped: fleetd cannot start its agentd: {e}");
        e.body(error, format!("run 'daffy fleet start {agent}' again"))
    })?;
    let (fleet, a, by, why) = (s.fleet.clone(), agent.clone(), by.clone(), reason.to_owned());
    let changed = blocking(move || {
        let done =
            fleet.write(|db| Ok(sup::start(db, &a, &by, &why))).map_err(|e| error_body(&e))?;
        done.map_err(|e| sup_body(&e))
    })
    .await?;
    s.queued.notify_waiters();
    Ok(changed)
}

/// Why `systemctl` on the agent VM failed.
struct Failed {
    error: String,
    outage: bool,
    kind: DriverKind,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.error)
    }
}

impl Failed {
    fn from_exe_dev(e: &ExecError) -> Self {
        let outage = matches!(e, ExecError::Api(_));
        Self { error: e.to_string(), outage, kind: DriverKind::ExeDev }
    }

    fn body(&self, error: String, hint: String) -> ErrorBody {
        if self.outage {
            let hint = match self.kind {
                DriverKind::ExeDev => {
                    format!("check the daffy-exe-api integration on the fleet VM; {hint}")
                }
                DriverKind::Aws => {
                    format!("check the fleet VM's AWS credentials, IAM role and network; {hint}")
                }
            };
            ErrorBody::new(watch::EXE_API_DOWN, error, Some(hint))
        } else {
            ErrorBody::new("error", error, Some(hint))
        }
    }
}

async fn exec(s: &Sup, agent: &AgentName, verb: &str) -> Result<(), Failed> {
    match s.driver.as_ref() {
        Driver::ExeDev(_) => {
            let answer = s.exe.exec(&systemctl(agent.as_str(), verb)).await;
            watch::exe_api(s, !matches!(answer, Err(ExecError::Api(_)))).await;
            answer.map(drop).map_err(|e| Failed::from_exe_dev(&e))
        }
        Driver::Aws(_) => {
            let action = if verb == "stop" { UnitAction::Stop } else { UnitAction::Start };
            let answer = s.driver.unit_action(agent.as_str(), "agentd", action).await;
            let outage = matches!(&answer, Err(e) if e.is_outage());
            watch::exe_api(s, !outage).await;
            answer.map_err(|e| Failed { error: e.to_string(), outage, kind: DriverKind::Aws })
        }
    }
}
