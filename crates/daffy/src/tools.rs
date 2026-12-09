//! `daffy tools` (`fleetd/gateway.md`, "Commands"): each command is one
//! request on fleetd's control socket. fleetd keeps the backends, the
//! catalog and the grants, and checks every name; this module prints the
//! answers.

use std::fmt::Write as _;
use std::time::Duration;

use clap::Subcommand;
use daffy_core::Timestamp;
use daffy_core::timefmt::{self, Zone};
use serde_json::{Value, json};

use crate::fleet::FleetClient;
use crate::output::{Ctx, Output};

/// `backend add` and `refresh` wait this long for fleetd: each lists a
/// backend's tools over MCP.
const REFRESH_WAIT: Duration = Duration::from_mins(10);

#[derive(Subcommand)]
pub enum ToolsCommand {
    /// The tool backends: URL, tool count, last refresh and its error
    Backends,
    /// Add, set or remove a tool backend
    Backend {
        #[command(subcommand)]
        command: BackendCommand,
    },
    /// List the tools of one backend, or of every backend, again
    Refresh { backend: Option<String> },
    /// The tool catalog, by name or matching a query
    List {
        /// Words to search for; any may match
        query: Vec<String>,
        /// Also show whether this agent may call each tool
        #[arg(long, value_name = "NAME")]
        agent: Option<String>,
    },
    /// An agent's grants and revokes
    Grants { agent: String },
    /// Let an agent call a tool (<backend>.<name>) or every tool of a backend (<backend>.*)
    Grant { agent: String, pattern: String },
    /// Stop an agent calling a tool or a backend's tools
    Revoke {
        agent: String,
        pattern: String,
        /// Why; the agent sees it when it calls the tool
        #[arg(long, required = true)]
        reason: String,
    },
    /// An agent's last tool calls, oldest first
    Calls {
        agent: String,
        #[arg(long, value_name = "N", default_value_t = 20)]
        limit: u32,
    },
}

#[derive(Subcommand)]
pub enum BackendCommand {
    /// Add an MCP server through its exe.dev integration's URL
    Add {
        /// The prefix of its tools, [a-z0-9-]+
        name: String,
        /// https://<integration>.int.exe.xyz/<path>
        url: String,
    },
    /// Point a backend at another URL, or switch how fleetd authenticates to it; its name,
    /// catalog and grants stay
    Set {
        name: String,
        /// integration: an exe.dev integration holds the credential; github-app: fleetd sends
        /// the GitHub App's token
        #[arg(long, required = true, value_parser = ["integration", "github-app"])]
        auth: String,
        /// The MCP URL: https://<integration>.int.exe.xyz/<path>, or for github-app
        /// `https://api.githubcopilot.com/mcp/`
        #[arg(long, required = true)]
        url: String,
    },
    /// Remove a backend: its tools are gone, its grants stay
    Rm { name: String },
}

impl ToolsCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Backends => "tools backends",
            Self::Backend { command: BackendCommand::Add { .. } } => "tools backend add",
            Self::Backend { command: BackendCommand::Set { .. } } => "tools backend set",
            Self::Backend { command: BackendCommand::Rm { .. } } => "tools backend rm",
            Self::Refresh { .. } => "tools refresh",
            Self::List { .. } => "tools list",
            Self::Grants { .. } => "tools grants",
            Self::Grant { .. } => "tools grant",
            Self::Revoke { .. } => "tools revoke",
            Self::Calls { .. } => "tools calls",
        }
    }
}

/// Runs `command` against fleetd.
pub fn execute(
    command: &ToolsCommand,
    fleet: &FleetClient,
    ctx: &mut Ctx<'_>,
) -> anyhow::Result<Output> {
    let (v, human) = match command {
        ToolsCommand::Backends => {
            let v = fleet.call("tools_backends", json!({}))?;
            let human = backends(&v);
            (v, human)
        }
        ToolsCommand::Backend { command: BackendCommand::Add { name, url } } => {
            let add = json!({ "name": name, "url": url });
            let v = fleet.waiting(REFRESH_WAIT).call("tools_backend_add", add)?;
            let human = format!("{name}: {} tools", v["tools"]);
            (v, human)
        }
        ToolsCommand::Backend { command: BackendCommand::Set { name, auth, url } } => {
            let set = json!({ "name": name, "auth": auth, "url": url });
            let v = fleet.waiting(REFRESH_WAIT).call("tools_backend_set", set)?;
            let human = format!("{name}: {} tools", v["tools"]);
            (v, human)
        }
        ToolsCommand::Backend { command: BackendCommand::Rm { name } } => {
            (fleet.call("tools_backend_rm", json!({ "name": name }))?, String::new())
        }
        ToolsCommand::Refresh { backend } => {
            let v =
                fleet.waiting(REFRESH_WAIT).call("tools_refresh", json!({ "backend": backend }))?;
            let human = refreshed(&v);
            (v, human)
        }
        ToolsCommand::List { query, agent } => {
            let query = query.join(" ");
            let v = fleet.call("tools_list", json!({ "query": query, "agent": agent }))?;
            let human = list(&v, &query);
            (v, human)
        }
        ToolsCommand::Grants { agent } => {
            let v = fleet.call("tools_grants", json!({ "agent": agent }))?;
            let human = grants(&v);
            (v, human)
        }
        ToolsCommand::Grant { agent, pattern } => {
            let v = fleet.call("tools_grant", json!({ "agent": agent, "pattern": pattern }))?;
            unchanged(&v, &format!("{agent} has {pattern} already"), ctx)?;
            (v, String::new())
        }
        ToolsCommand::Revoke { agent, pattern, reason } => {
            let revoke = json!({ "agent": agent, "pattern": pattern, "reason": reason });
            let v = fleet.call("tools_revoke", revoke)?;
            unchanged(&v, &format!("{agent} has no grant of {pattern} to revoke"), ctx)?;
            (v, String::new())
        }
        ToolsCommand::Calls { agent, limit } => {
            let v = fleet.call("tools_calls", json!({ "agent": agent, "limit": limit }))?;
            let human = calls(&v);
            (v, human)
        }
    };
    Ok(Output::new(v, human))
}

/// A grant or revoke that changed nothing is a note on stderr.
fn unchanged(v: &Value, note: &str, ctx: &mut Ctx<'_>) -> std::io::Result<()> {
    if v["changed"] == false { ctx.info(note) } else { Ok(()) }
}

const NO_BACKENDS: &str = "no tool backends. Add one with daffy tools backend add <name> <url>.";

fn rows<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map_or(&[], Vec::as_slice)
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("-")
}

/// A time in UTC, or `none`.
fn at(v: &Value, none: &str) -> String {
    v.as_i64().map_or_else(|| none.to_owned(), |t| timefmt::absolute(Timestamp(t), &Zone::utc()))
}

/// `<name>  <url>  <n> tools  refreshed <time>  [<error>]` per backend.
fn backends(v: &Value) -> String {
    let all = rows(v, "backends");
    if all.is_empty() {
        return NO_BACKENDS.into();
    }
    let mut out = String::new();
    for b in all {
        let refreshed = at(&b["refreshed_at"], "never");
        // An integration is the default: only another auth is shown.
        let auth = match b["auth"].as_str() {
            Some(a) if a != "integration" => format!("{a}  "),
            _ => String::new(),
        };
        let _ = write!(
            out,
            "{}  {}  {auth}{} tools  refreshed {refreshed}",
            s(&b["name"]),
            s(&b["url"]),
            b["tools"]
        );
        if let Some(e) = b["error"].as_str() {
            let _ = write!(out, "  [{}]", e.lines().next().unwrap_or_default());
        }
        out.push('\n');
    }
    out.trim_end().to_owned()
}

/// `<name>: <n> tools, <added> new, <gone> gone` per backend, or its error.
fn refreshed(v: &Value) -> String {
    let all = rows(v, "backends");
    if all.is_empty() {
        return NO_BACKENDS.into();
    }
    let lines: Vec<String> = all
        .iter()
        .map(|b| match b["error"].as_str() {
            Some(e) => format!("{}: refresh failed: {e}", s(&b["name"])),
            None => format!(
                "{}: {} tools, {} new, {} gone",
                s(&b["name"]),
                b["tools"],
                b["added"],
                b["gone"]
            ),
        })
        .collect();
    lines.join("\n")
}

/// `<tool>  [<status>  ]<ro|rw>  <first line of description>` per tool, and
/// `  [gone <time>]` after a tool no backend offers now.
fn list(v: &Value, query: &str) -> String {
    let all = rows(v, "tools");
    if all.is_empty() {
        return if query.is_empty() {
            "the catalog is empty. Add a backend, or run daffy tools refresh.".into()
        } else {
            format!("no tools match \"{query}\".")
        };
    }
    let mut out = String::new();
    for t in all {
        let _ = write!(out, "{}  ", s(&t["tool"]));
        if let Some(status) = t["status"].as_str() {
            let _ = write!(out, "{status}  ");
        }
        let mode = if t["read_only"] == true { "ro" } else { "rw" };
        let first =
            t["description"].as_str().unwrap_or_default().lines().next().unwrap_or_default();
        let _ = write!(out, "{mode}  {first}");
        if !t["gone_at"].is_null() {
            let _ = write!(out, "  [gone {}]", at(&t["gone_at"], "-"));
        }
        out.push('\n');
    }
    out.trim_end().to_owned()
}

/// `<pattern>  granted <time> by <actor>` or `<pattern>  revoked <time> by
/// <actor>: <reason>` per row.
fn grants(v: &Value) -> String {
    let all = rows(v, "grants");
    if all.is_empty() {
        return format!(
            "no grants. Grant a tool with daffy tools grant {} <backend>.<name>.",
            s(&v["agent"])
        );
    }
    let lines: Vec<String> = all
        .iter()
        .map(|g| {
            let pattern = s(&g["pattern"]);
            let from = g["from"].as_str().map_or(String::new(), |a| format!("  (from {a})"));
            let line = if g["revoked_at"].is_null() {
                format!(
                    "{pattern}  granted {} by {}",
                    at(&g["granted_at"], "-"),
                    s(&g["granted_by"])
                )
            } else {
                format!(
                    "{pattern}  revoked {} by {}: {}",
                    at(&g["revoked_at"], "-"),
                    s(&g["revoked_by"]),
                    s(&g["reason"])
                )
            };
            line + &from
        })
        .collect();
    lines.join("\n")
}

/// `<time>  <step_id>/<n>  <tool>  <outcome>  <ms>ms` per call; a call in
/// flight shows `sent`.
fn calls(v: &Value) -> String {
    let all = rows(v, "calls");
    if all.is_empty() {
        return "no tool calls.".into();
    }
    let lines: Vec<String> = all
        .iter()
        .map(|c| {
            let outcome = c["outcome"].as_str().unwrap_or_else(|| s(&c["state"]));
            let ms =
                c["duration_ms"].as_u64().map_or_else(|| "-".to_owned(), |ms| format!("{ms}ms"));
            format!(
                "{}  {}/{}  {}  {outcome}  {ms}",
                at(&c["started_at"], "-"),
                c["step_id"],
                c["n"],
                s(&c["tool"])
            )
        })
        .collect();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_767_225_600_000;

    #[test]
    fn backends_and_refreshes_print_one_line_each() {
        let v = json!({"backends": [
            {"name": "github", "url": "https://api.githubcopilot.com/mcp/", "auth": "github-app",
             "tools": 46, "refreshed_at": T, "error": null},
            {"name": "gitlab", "url": "https://gitlab-mcp.int.exe.xyz/mcp/", "tools": 0,
             "refreshed_at": null, "error": "connect refused\nmore"}
        ]});
        assert_eq!(
            backends(&v),
            "github  https://api.githubcopilot.com/mcp/  github-app  46 tools  refreshed 2026-01-01 00:00 +00:00\n\
             gitlab  https://gitlab-mcp.int.exe.xyz/mcp/  0 tools  refreshed never  [connect refused]"
        );
        assert_eq!(backends(&json!({"backends": []})), NO_BACKENDS);
        let r = json!({"backends": [
            {"name": "github", "tools": 46, "added": 1, "gone": 2, "error": null},
            {"name": "gitlab", "tools": null, "added": null, "gone": null, "error": "backend gitlab: down"}
        ]});
        assert_eq!(
            refreshed(&r),
            "github: 46 tools, 1 new, 2 gone\ngitlab: refresh failed: backend gitlab: down"
        );
    }

    #[test]
    fn the_list_shows_mode_status_and_gone_tools() {
        let v = json!({"tools": [
            {"tool": "github.get_me", "read_only": true, "description": "Get me.\nMore.",
             "gone_at": null, "status": "granted"},
            {"tool": "github.old", "read_only": false, "description": "", "gone_at": T, "status": null}
        ]});
        assert_eq!(
            list(&v, ""),
            "github.get_me  granted  ro  Get me.\ngithub.old  rw    [gone 2026-01-01 00:00 +00:00]"
        );
        assert_eq!(list(&json!({"tools": []}), "zebra"), "no tools match \"zebra\".");
    }

    #[test]
    fn grants_and_calls_print_one_line_per_row() {
        let v = json!({"agent": "pm", "grants": [
            {"pattern": "github.*", "granted_at": T, "granted_by": "operator",
             "revoked_at": null, "revoked_by": null, "reason": null},
            {"pattern": "github.delete_repository", "granted_at": null, "granted_by": null,
             "revoked_at": T, "revoked_by": "dashboard:op@example.com", "reason": "too broad"},
            {"pattern": "lab.*", "granted_at": T, "granted_by": "operator",
             "revoked_at": null, "revoked_by": null, "reason": null, "from": "researcher"}
        ]});
        assert_eq!(
            grants(&v),
            "github.*  granted 2026-01-01 00:00 +00:00 by operator\n\
             github.delete_repository  revoked 2026-01-01 00:00 +00:00 by dashboard:op@example.com: too broad\n\
             lab.*  granted 2026-01-01 00:00 +00:00 by operator  (from researcher)"
        );
        let c = json!({"calls": [
            {"started_at": T, "step_id": 5, "n": 1, "tool": "github.get_me", "state": "done",
             "outcome": "ok", "duration_ms": 120},
            {"started_at": T, "step_id": 5, "n": 2, "tool": "github.get_me", "state": "sent",
             "outcome": null, "duration_ms": null}
        ]});
        assert_eq!(
            calls(&c),
            "2026-01-01 00:00 +00:00  5/1  github.get_me  ok  120ms\n\
             2026-01-01 00:00 +00:00  5/2  github.get_me  sent  -"
        );
        assert_eq!(calls(&json!({"calls": []})), "no tool calls.");
    }
}
