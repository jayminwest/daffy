//! `daffy restore` and `daffy replica` (`agentd/replication.md`, "Restore"
//! and "Failures"): each is one request on fleetd's control socket. fleetd
//! does the work; this module prints the answer.

use clap::Subcommand;
use daffy_core::Timestamp;
use daffy_core::timefmt::{self, Zone};
use serde_json::{Value, json};

use crate::fleet::FleetClient;
use crate::output::Output;

#[derive(Subcommand)]
pub enum ReplicaCommand {
    /// Replace a corrupt replica with an empty one: the agent sends its whole log again
    Rebuild { agent: String },
}

impl ReplicaCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Rebuild { .. } => "replica rebuild",
        }
    }
}

/// `daffy restore <agent>`: step 1 of a restore. Prints the new epoch and
/// the last event the restore gives back.
pub fn restore(agent: &str, fleet: &FleetClient) -> anyhow::Result<Output> {
    let v = fleet.call("restore", json!({ "agent": agent }))?;
    let at = v["ts"].as_i64().map_or_else(
        || "no events".to_owned(),
        |ts| timefmt::absolute(Timestamp(ts), &Zone::utc()),
    );
    let human = format!(
        "epoch {}: the replica holds seq 1 to {} ({at}); later events are lost.\n\
         Next: run sudo daffy-restore on {agent}'s VM",
        v["epoch"], v["replicated_seq"],
    );
    Ok(Output::new(v, human))
}

/// Runs `command` against fleetd.
pub fn execute(command: &ReplicaCommand, fleet: &FleetClient) -> anyhow::Result<Output> {
    match command {
        ReplicaCommand::Rebuild { agent } => {
            let v: Value = fleet.call("replica_rebuild", json!({ "agent": agent }))?;
            let human =
                format!("epoch {}: the replica is empty; {agent} sends its log again", v["epoch"]);
            Ok(Output::new(v, human))
        }
    }
}
