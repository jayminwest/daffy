//! `daffy git` (`fleetd/github-app.md`, "Commands"): which repos each
//! agent's git reaches through fleetd's `/v1/git`. Each command is one
//! request on fleetd's control socket; fleetd checks the agent, the repo
//! and the App's installation, and writes the `fleet_events` row.

use clap::Subcommand;
use daffy_core::Timestamp;
use daffy_core::timefmt::{self, Zone};
use serde_json::{Value, json};

use crate::fleet::FleetClient;
use crate::output::{Ctx, Output};

#[derive(Subcommand)]
pub enum GitCommand {
    /// The repo grants of one agent, or of every agent
    Grants { agent: Option<String> },
    /// Let an agent's git fetch from and push to <owner>/<repo>
    Grant {
        agent: String,
        /// <owner>/<repo>, for example jayminwest/daffy
        repo: String,
        /// Clone and fetch only: a push is refused
        #[arg(long)]
        readonly: bool,
    },
    /// Stop an agent's git reaching <owner>/<repo>, from its next request
    Revoke {
        agent: String,
        repo: String,
        /// Why; the agent's git prints it on its next request
        #[arg(long, required = true)]
        reason: String,
    },
}

impl GitCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Grants { .. } => "git grants",
            Self::Grant { .. } => "git grant",
            Self::Revoke { .. } => "git revoke",
        }
    }
}

/// Runs `command` against fleetd.
pub fn execute(
    command: &GitCommand,
    fleet: &FleetClient,
    ctx: &mut Ctx<'_>,
) -> anyhow::Result<Output> {
    match command {
        GitCommand::Grants { agent } => {
            let v = fleet.call("git_grants", json!({ "agent": agent }))?;
            let human = grants(&v);
            Ok(Output::new(v, human))
        }
        GitCommand::Grant { agent, repo, readonly } => {
            let grant = json!({ "agent": agent, "repo": repo, "readonly": readonly });
            let v = fleet.call("git_grant", grant)?;
            if v["changed"] == false {
                ctx.info(&format!("{agent} has {} on {repo} already", s(&v["access"])))?;
            }
            Ok(Output::new(v, String::new()))
        }
        GitCommand::Revoke { agent, repo, reason } => {
            let revoke = json!({ "agent": agent, "repo": repo, "reason": reason });
            let v = fleet.call("git_revoke", revoke)?;
            if v["changed"] == false {
                ctx.info(&format!("{agent} has no git grant of {repo} to revoke"))?;
            }
            Ok(Output::new(v, String::new()))
        }
    }
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("-")
}

/// A time in UTC.
fn at(v: &Value) -> String {
    v.as_i64().map_or_else(|| "-".to_owned(), |t| timefmt::absolute(Timestamp(t), &Zone::utc()))
}

/// `<agent>  <repo>  <read|write>  granted <time> by <actor>`, or
/// `...  revoked <time> by <actor>: <reason>`, per row.
fn grants(v: &Value) -> String {
    let all = v["grants"].as_array().map_or(&[][..], Vec::as_slice);
    if all.is_empty() {
        return "no git grants. Grant a repo with daffy git grant <agent> <owner>/<repo>.".into();
    }
    let lines: Vec<String> = all
        .iter()
        .map(|g| {
            let head = format!("{}  {}  {}", s(&g["agent"]), s(&g["repo"]), s(&g["access"]));
            let r = &g["revoked"];
            if r.is_null() {
                format!("{head}  granted {} by {}", at(&g["granted_at"]), s(&g["granted_by"]))
            } else {
                format!("{head}  revoked {} by {}: {}", at(&r["at"]), s(&r["by"]), s(&r["reason"]))
            }
        })
        .collect();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_767_225_600_000;

    #[test]
    fn grants_print_one_line_per_row() {
        let v = json!({"grants": [
            {"agent": "pm", "repo": "o/r", "access": "write", "granted_at": T,
             "granted_by": "operator", "revoked": null},
            {"agent": "qa", "repo": "o/s", "access": "read", "granted_at": T,
             "granted_by": "operator",
             "revoked": {"at": T, "by": "operator", "reason": "done"}}
        ]});
        assert_eq!(
            grants(&v),
            "pm  o/r  write  granted 2026-01-01 00:00 +00:00 by operator\n\
             qa  o/s  read  revoked 2026-01-01 00:00 +00:00 by operator: done"
        );
        assert!(grants(&json!({"grants": []})).starts_with("no git grants."));
    }
}
