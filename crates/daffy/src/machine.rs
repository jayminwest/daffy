//! `daffy machine` (`fleetd/self-hosted.md`, "Machine registry schema"):
//! the machines that may enroll and sign `:8081` requests. Each command is
//! one request on fleetd's control socket. Times print in UTC.

use std::fmt::Write as _;

use clap::Subcommand;
use daffy_core::Timestamp;
use daffy_core::timefmt::{self, Zone};
use serde_json::{Value, json};

use crate::fleet::FleetClient;
use crate::output::Output;

#[derive(Subcommand)]
pub enum MachineCommand {
    /// Invite a machine to enroll: print its one-time join token
    Invite {
        /// The machine's name: [a-z0-9-]+
        name: String,
        /// agent or pass
        #[arg(long, default_value = "agent")]
        kind: String,
        /// Join-token lifetime in seconds [default: 86400 for agent, 600 for pass]
        #[arg(long, value_name = "SECONDS")]
        ttl: Option<i64>,
    },
    /// List the machines of the registry
    Ls {
        /// Only machines of this kind: agent or pass
        #[arg(long, value_name = "KIND")]
        kind: Option<String>,
        /// Only machines in this standing: invited, enrolled or revoked
        #[arg(long, value_name = "STANDING")]
        standing: Option<String>,
    },
    /// Revoke a machine: its requests and re-enrollment are refused from now
    Revoke {
        /// The machine's name
        name: String,
    },
}

impl MachineCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Invite { .. } => "machine invite",
            Self::Ls { .. } => "machine ls",
            Self::Revoke { .. } => "machine revoke",
        }
    }
}

/// Runs `command` against fleetd.
pub fn execute(command: &MachineCommand, fleet: &FleetClient) -> anyhow::Result<Output> {
    match command {
        MachineCommand::Invite { name, kind, ttl } => {
            let mut args = json!({ "name": name, "kind": kind });
            if let Some(ttl) = ttl {
                args["ttl_seconds"] = json!(ttl);
            }
            let v = fleet.call("machine_invite", args)?;
            let human = invite(&v);
            Ok(Output::new(v, human))
        }
        MachineCommand::Ls { kind, standing } => {
            let v = fleet.call("machine_ls", json!({ "kind": kind, "standing": standing }))?;
            let human = machines(&v);
            Ok(Output::new(v, human))
        }
        MachineCommand::Revoke { name } => {
            let v = fleet.call("machine_revoke", json!({ "name": name }))?;
            let human = format!("revoked {}", s(&v["name"]));
            Ok(Output::new(v, human))
        }
    }
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("-")
}

/// A time in UTC.
fn at(v: &Value) -> String {
    v.as_i64().map_or_else(
        || "-".to_owned(),
        |t| timefmt::absolute(Timestamp(t.saturating_mul(1000)), &Zone::utc()),
    )
}

/// `name`, `kind`, `expires_at` and the one-time `join_token`, one per line.
fn invite(v: &Value) -> String {
    format!(
        "name: {}\nkind: {}\nexpires_at: {}\njoin_token: {}",
        s(&v["name"]),
        s(&v["kind"]),
        at(&v["expires_at"]),
        s(&v["join_token"]),
    )
}

/// One line per machine, or `no machines...`.
fn machines(v: &Value) -> String {
    let all = v["machines"].as_array().map_or(&[][..], Vec::as_slice);
    if all.is_empty() {
        return "no machines. Invite one with daffy machine invite <name>.".into();
    }
    all.iter().map(machine_line).collect::<Vec<_>>().join("\n")
}

/// `<name>  <kind>  <standing>`, then `expires_at`, `enrolled_at` and
/// `revoked_at` when each applies.
fn machine_line(m: &Value) -> String {
    let mut line = format!("{}  {}  {}", s(&m["name"]), s(&m["kind"]), s(&m["standing"]));
    let fields = [
        ("expires_at", "expires_at"),
        ("consumed_at", "enrolled_at"),
        ("revoked_at", "revoked_at"),
    ];
    for (key, label) in fields {
        if !m[key].is_null() {
            let _ = write!(line, "  {label} {}", at(&m[key]));
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_767_225_600;

    #[test]
    fn invite_and_ls_print_the_fields_in_utc() {
        let v = json!({"name": "agent-a", "kind": "agent", "join_token": "tok", "expires_at": T});
        assert_eq!(
            invite(&v),
            "name: agent-a\nkind: agent\nexpires_at: 2026-01-01 00:00 +00:00\njoin_token: tok"
        );
        let v = json!({"machines": [
            {"name": "agent-a", "kind": "agent", "standing": "invited",
             "created_at": T, "expires_at": T + 600, "consumed_at": null, "revoked_at": null},
            {"name": "b", "kind": "pass", "standing": "enrolled",
             "created_at": T, "expires_at": null, "consumed_at": T + 5, "revoked_at": null},
            {"name": "c", "kind": "agent", "standing": "revoked",
             "created_at": T, "expires_at": null, "consumed_at": null, "revoked_at": T + 9}
        ]});
        assert_eq!(
            machines(&v),
            "agent-a  agent  invited  expires_at 2026-01-01 00:10 +00:00\n\
             b  pass  enrolled  enrolled_at 2026-01-01 00:00 +00:00\n\
             c  agent  revoked  revoked_at 2026-01-01 00:00 +00:00"
        );
        assert!(machines(&json!({"machines": []})).starts_with("no machines."));
    }
}
