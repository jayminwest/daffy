//! `daffy fleet pause|resume|compact <agent> | <agent>/<name>`
//! (`fleetd/supervision.md`, "Commands (CLI on the fleet VM)", daffy-acac):
//! the operator's command to an agent or to a running subagent, through
//! fleetd, as the dashboard's Pause, Resume and Compact. fleetd queues it;
//! the agentd of that agent or subagent applies it at its next poll.

use clap::Subcommand;
use serde_json::{Value, json};

use crate::client::Remote;
use crate::fleet::FleetClient;

#[derive(Subcommand)]
pub enum OperatorCommand {
    /// Pause an agent or a subagent through fleetd, as the dashboard's Pause
    Pause(Target),
    /// Resume an agent or a subagent that the operator paused
    Resume(Target),
    /// Ask an agent or a subagent to compact its context
    Compact(Target),
}

#[derive(clap::Args)]
pub struct Target {
    /// An agent, or a subagent's path such as pm/verifier (see 'daffy fleet children')
    pub agent: String,
    /// Why; the agent's log shows it
    #[arg(long)]
    pub reason: Option<String>,
}

impl OperatorCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Pause(_) => "fleet pause",
            Self::Resume(_) => "fleet resume",
            Self::Compact(_) => "fleet compact",
        }
    }

    fn parts(&self) -> (&'static str, &Target) {
        match self {
            Self::Pause(t) => ("pause", t),
            Self::Resume(t) => ("resume", t),
            Self::Compact(t) => ("compact", t),
        }
    }

    /// Sends the command to fleetd: its answer `{agent, op, id}` and the
    /// line that says it is queued.
    ///
    /// # Errors
    ///
    /// fleetd's refusal (no such agent or subagent, a refused resume), or
    /// `fleetd_down`.
    pub fn execute(&self, fleet: &FleetClient) -> Result<(Value, String), Remote> {
        let (op, t) = self.parts();
        let args = json!({ "agent": t.agent, "command": op, "reason": t.reason });
        let v = fleet.call("fleet_command", args)?;
        let human = queued(&v);
        Ok((v, human))
    }
}

/// `<op> queued for <agent> as command <id>; agentd applies it at its next
/// poll`.
fn queued(v: &Value) -> String {
    let op = v["op"].as_str().unwrap_or_default();
    let agent = v["agent"].as_str().unwrap_or_default();
    format!("{op} queued for {agent} as command {}; agentd applies it at its next poll", v["id"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_names_the_op_the_path_and_the_id() {
        let v = json!({"agent": "pm/verifier", "op": "pause", "id": 7});
        assert_eq!(
            queued(&v),
            "pause queued for pm/verifier as command 7; agentd applies it at its next poll"
        );
    }
}
