//! `daffy fleet` (`fleetd/supervision.md`, "Commands"): each command is one
//! request on fleetd's control socket. fleetd derives the status, keeps the
//! switches and the alerts; this module prints the answers.

use std::fmt::Write as _;
use std::time::Duration;

use clap::Subcommand;
use daffy_core::fleet::FleetEvent;
use daffy_core::logline::{self, Days};
use daffy_core::timefmt::{self, Zone};
use daffy_core::units::parse_duration;
use daffy_core::{Seq, Timestamp};
use serde_json::{Value, json};

use daffy_core::control::ErrorBody;

use crate::client::Remote;
use crate::edge_secret::EdgeSecretCommand;
use crate::fleet::FleetClient;
use crate::fleet_command::OperatorCommand;
use crate::output::{Ctx, Output};

#[derive(Subcommand)]
pub enum FleetCommand {
    /// The status of each agent, or one agent's or child's view
    Status {
        /// An agent, or a child path such as pm/sub-12 (see 'daffy fleet children')
        agent: Option<String>,
    },
    /// The children of one agent at every depth: its subsessions and subagents
    Children { agent: String },
    #[command(flatten)]
    Operator(OperatorCommand),
    /// Turn the kill switch on: every agent pauses, every model call is refused
    Kill {
        /// Why; the alerts and each agent's log show it
        #[arg(long, required = true)]
        reason: String,
    },
    /// Turn the kill switch off: agents that are not held resume
    Unkill {
        #[arg(long)]
        reason: Option<String>,
    },
    /// Set the fleet budget in USD for the UTC day, or turn it off
    Budget {
        /// Dollars, for example 12.50
        #[arg(required_unless_present = "off", conflicts_with = "off")]
        usd: Option<String>,
        /// No fleet budget
        #[arg(long)]
        off: bool,
    },
    /// Hold one agent: it pauses and its model calls are refused
    Hold {
        agent: String,
        /// Why; the agent's log shows it
        #[arg(long, required = true)]
        reason: String,
    },
    /// Release a held agent: it resumes unless the kill switch is on
    Release {
        agent: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Kill one agent: hold it, then stop its agentd. Its log, replica and definition stay
    Stop {
        agent: String,
        /// Why; the agent's log shows it
        #[arg(long, required = true)]
        reason: String,
    },
    /// Start a killed agent: start its agentd, then release it
    Start {
        agent: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// The alert rows, oldest first
    Alerts {
        /// Only alerts of the last <duration>, for example 2h
        #[arg(long, value_name = "DURATION", default_value = "24h", conflicts_with = "open")]
        since: String,
        /// Only the open alerts (not acknowledged), of any age
        #[arg(long)]
        open: bool,
    },
    /// Acknowledge alerts by seq: they are no longer open. Nothing changes in an agent
    Ack {
        /// The seq of each alert, from 'daffy fleet alerts'
        #[arg(required = true, value_name = "SEQ")]
        seqs: Vec<u64>,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// fleetd's log (`fleet_events`), oldest first
    Log {
        /// Only the events of this agent
        #[arg(long, value_name = "NAME")]
        agent: Option<String>,
        /// Only events after this seq
        #[arg(long, value_name = "SEQ", default_value_t = 0)]
        after: u64,
    },
    /// The edge secret the fleetd peer integration adds; as root: sudo daffy fleet edge-secret ...
    EdgeSecret {
        #[command(subcommand)]
        command: EdgeSecretCommand,
    },
    /// Send a chat message to an agent's DM, a room or a thread (fleetd/chat.md)
    Send(crate::chat::Send),
}

impl FleetCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Status { .. } => "fleet status",
            Self::Children { .. } => "fleet children",
            Self::Operator(c) => c.name(),
            Self::Kill { .. } => "fleet kill",
            Self::Unkill { .. } => "fleet unkill",
            Self::Budget { .. } => "fleet budget",
            Self::Hold { .. } => "fleet hold",
            Self::Release { .. } => "fleet release",
            Self::Stop { .. } => "fleet stop",
            Self::Start { .. } => "fleet start",
            Self::Alerts { .. } => "fleet alerts",
            Self::Ack { .. } => "fleet ack",
            Self::Log { .. } => "fleet log",
            Self::EdgeSecret { .. } => "fleet edge-secret",
            Self::Send(_) => "fleet send",
        }
    }
}

/// Runs `command` against fleetd.
pub fn execute(
    command: &FleetCommand,
    fleet: &FleetClient,
    ctx: &mut Ctx<'_>,
) -> anyhow::Result<Output> {
    let (v, human) = match command {
        FleetCommand::Status { agent: Some(a) } => {
            let v = fleet.call("fleet_status", json!({ "agent": a }))?;
            let human = if a.contains('/') { child_view(&v) } else { view(&v) };
            (v, human)
        }
        FleetCommand::Status { agent: None } => {
            let v = fleet.call("fleet_status", json!({}))?;
            let human = table(&v);
            (v, human)
        }
        FleetCommand::Children { agent } => {
            let v = fleet.call("fleet_children", json!({ "agent": agent }))?;
            let human = children(&v);
            (v, human)
        }
        FleetCommand::Operator(c) => c.execute(fleet)?,
        FleetCommand::Kill { reason } => {
            let v = fleet.call("fleet_kill", json!({ "reason": reason }))?;
            unchanged(&v, "the kill switch was already on", ctx)?;
            (v, String::new())
        }
        FleetCommand::Unkill { reason } => {
            let v = fleet.call("fleet_unkill", json!({ "reason": reason }))?;
            unchanged(&v, "the kill switch was already off", ctx)?;
            (v, String::new())
        }
        FleetCommand::Budget { usd, .. } => {
            let v = fleet.call("fleet_budget", json!({ "usd": usd }))?;
            let human =
                format!("fleet budget {} -> {}", usd_or_off(&v["old"]), usd_or_off(&v["new"]));
            (v, human)
        }
        FleetCommand::Hold { agent, reason } => {
            let v = fleet.call("fleet_hold", json!({ "agent": agent, "reason": reason }))?;
            unchanged(&v, &format!("{agent} was already held"), ctx)?;
            (v, String::new())
        }
        FleetCommand::Release { agent, reason } => {
            let v = fleet.call("fleet_release", json!({ "agent": agent, "reason": reason }))?;
            unchanged(&v, &format!("{agent} was not held"), ctx)?;
            (v, String::new())
        }
        FleetCommand::Stop { agent, reason } => {
            let v = fleet.call("fleet_stop", json!({ "agent": agent, "reason": reason }))?;
            unchanged(&v, &format!("{agent} was already stopped"), ctx)?;
            (v, String::new())
        }
        FleetCommand::Start { agent, reason } => {
            let v = fleet.call("fleet_start", json!({ "agent": agent, "reason": reason }))?;
            unchanged(&v, &format!("{agent} was not stopped"), ctx)?;
            (v, String::new())
        }
        FleetCommand::Alerts { since, open } => alerts_of(fleet, since, *open)?,
        FleetCommand::Send(send) => send.execute(fleet)?,
        // Root's files, not fleetd: `cli::dispatch` runs it before it needs the socket.
        FleetCommand::EdgeSecret { .. } => unreachable!("cli::dispatch runs edge-secret"),
        FleetCommand::Ack { seqs, note } => {
            let v = fleet.call("fleet_ack", json!({ "seqs": seqs, "note": note }))?;
            unchanged(&v, "the alerts were already acknowledged", ctx)?;
            (v, String::new())
        }
        FleetCommand::Log { agent, after } => {
            let v = fleet.call("fleet_log", json!({ "agent": agent, "after": after }))?;
            let human = log(&v);
            (v, human)
        }
    };
    Ok(Output::new(v, human))
}

/// `daffy fleet alerts`: the rows of the last `since`, or the open ones.
fn alerts_of(fleet: &FleetClient, since: &str, open: bool) -> Result<(Value, String), Remote> {
    let back = since_ms(since)?;
    let v = fleet.call("fleet_alerts", json!({ "since_ms": back, "open": open }))?;
    let none =
        if open { "no open alerts.".into() } else { format!("no alerts in the last {since}.") };
    let human = alerts(&v, &none);
    Ok((v, human))
}

/// A switch that was already set is a note on stderr, not a failure.
fn unchanged(v: &Value, note: &str, ctx: &mut Ctx<'_>) -> std::io::Result<()> {
    if v["changed"] == false { ctx.info(note) } else { Ok(()) }
}

fn since_ms(since: &str) -> Result<u64, Remote> {
    let d: Duration = parse_duration(since).map_err(|e| {
        Remote(ErrorBody::new(
            "usage",
            e.to_string(),
            Some("give --since a duration, for example 2h or 7d".into()),
        ))
    })?;
    Ok(u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn usd_or_off(v: &Value) -> String {
    v.as_str().map_or_else(|| "off".to_owned(), |u| format!("${u}"))
}

fn text(v: &Value) -> String {
    match v {
        Value::Null => "-".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn codes(v: &Value) -> String {
    let codes: Vec<String> = v.as_array().into_iter().flatten().map(text).collect();
    if codes.is_empty() { "-".into() } else { codes.join(",") }
}

/// The switches and the pusher's lag, then one line per agent:
/// `<agent>  <status>  lag <n>  v<running>/<latest>  $<cost> 24h
/// [upstream <name>]  alerts <codes>`. `upstream` is the served upstream
/// of its most recent call in the last 24 h, when it reported one.
fn table(v: &Value) -> String {
    let kill = if v["kill_switch"] == true { "on" } else { "off" };
    let lag = v["alert_cursor"]["lag"].as_u64().unwrap_or(0);
    let mut out = format!(
        "kill switch {kill}  fleet budget {}  alert lag {lag}\n",
        usd_or_off(&v["fleet_budget"])
    );
    let agents = v["agents"].as_array().cloned().unwrap_or_default();
    if agents.is_empty() {
        out.push_str("no agents. Add one with daffy def add <agent> <file>.");
        return out;
    }
    for a in &agents {
        let _ = writeln!(
            out,
            "{}  {}  lag {}  v{}/v{}  ${} 24h{}  alerts {}",
            text(&a["agent"]),
            text(&a["status"]),
            a["lag"],
            text(&a["running"]),
            text(&a["latest"]),
            text(&a["usage"]["cost"]),
            upstream_note(&a["upstream"]),
            codes(&a["alerts"]),
        );
    }
    out.trim_end().to_owned()
}

/// `  upstream <name>` when `v` names one, else nothing: the old line
/// keeps its shape for an agent that has not called yet.
fn upstream_note(v: &Value) -> String {
    v.as_str().map_or_else(String::new, |u| format!("  upstream {u}"))
}

/// One line per child, a subagent's subsessions after it: `<path>  <kind>
/// [<context>]  <status>  <model>  <started>  <n> steps  $<cost>
/// [upstream <name>]  [<worktree>]`.
fn children(v: &Value) -> String {
    let rows = v["children"].as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        return format!("{} has no children.", text(&v["agent"]));
    }
    let mut out = String::new();
    for c in &rows {
        let _ = writeln!(out, "{}", child_line(c));
    }
    out.trim_end().to_owned()
}

/// One child's line of [`children`].
fn child_line(c: &Value) -> String {
    let utc = Zone::utc();
    let at = c["started_at"].as_i64().map_or("-".into(), |t| timefmt::absolute(Timestamp(t), &utc));
    let kind = match c["context"].as_str() {
        Some(context) => format!("{} {context}", text(&c["kind"])),
        None => text(&c["kind"]),
    };
    let cost = daffy_core::units::Usd(c["cost_micros"].as_u64().unwrap_or(0));
    let mut line = format!(
        "{}  {kind}  {}  {}  {at}  {} steps  ${cost}",
        text(&c["path"]),
        text(&c["status"]),
        text(&c["model"]),
        c["steps"],
    );
    line.push_str(&upstream_note(&c["upstream"]));
    if let Some(worktree) = c["worktree"].as_str() {
        let _ = write!(line, "  {worktree}");
    }
    line
}

/// One child's view: its line of [`children`], then its 24 h usage.
fn child_view(c: &Value) -> String {
    format!("{}\n{}", child_line(c), usage_line(&c["usage"]))
}

/// `24h: <calls> calls  $<cost>  <in> in  <out> out  cache hit <rate>`.
fn usage_line(u: &Value) -> String {
    let hit = u["cache_hit_rate"].as_f64().map_or("-".into(), |r| format!("{:.0}%", r * 100.0));
    format!(
        "24h: {} calls  ${}  {} in  {} out  cache hit {hit}",
        u["calls"],
        text(&u["cost"]),
        u["input_tokens"],
        u["output_tokens"],
    )
}

/// One agent's view, one fact per line.
fn view(a: &Value) -> String {
    let utc = Zone::utc();
    let at = |v: &Value| v.as_i64().map_or("-".into(), |t| timefmt::absolute(Timestamp(t), &utc));
    let mut out = format!("{}  {}\n", text(&a["agent"]), text(&a["status"]));
    if !a["stopped"].is_null() {
        let _ = writeln!(out, "stopped: {}", text(&a["stopped"]));
    }
    if !a["held"].is_null() {
        let _ = writeln!(out, "held: {}", text(&a["held"]));
    }
    if !a["rejected"].is_null() {
        let _ = writeln!(out, "rejected: {}", text(&a["rejected"]));
    }
    let _ = writeln!(out, "vm {}  last contact {}", text(&a["vm"]), at(&a["last_contact"]));
    let _ = writeln!(
        out,
        "seq {}  replicated {}  lag {}",
        a["agent_seq"], a["replicated_seq"], a["lag"]
    );
    let _ = writeln!(out, "definition v{}  latest v{}", text(&a["running"]), text(&a["latest"]));
    if let Some(upstream) = a["upstream"].as_str() {
        let _ = writeln!(out, "upstream {upstream}");
    }
    let _ = writeln!(out, "started {}", at(&a["started"]["ts"]));
    let _ = writeln!(out, "{}", usage_line(&a["usage"]));
    let _ = write!(out, "alerts {}", codes(&a["alerts"]));
    out
}

/// `<seq>  <time>  <agent|fleet>  <code>  <delivery>  <open|acked>  <first
/// line>` per alert; a procedure push (`proc:<name>`, its run's status)
/// has `-` for open or acked; a failed push ends with `  [<error>]`.
/// `none` when there is no row.
fn alerts(v: &Value, none: &str) -> String {
    let rows = v["alerts"].as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        return none.to_owned();
    }
    let utc = Zone::utc();
    let mut out = String::new();
    for r in &rows {
        let ts = r["ts"].as_i64().map_or("-".into(), |t| timefmt::absolute(Timestamp(t), &utc));
        let who = r["agent"].as_str().unwrap_or("fleet");
        let first = r["text"].as_str().unwrap_or_default().lines().next().unwrap_or_default();
        let d = &r["delivery"];
        let state = d["state"].as_str().unwrap_or("pending");
        let open = match (r["kind"].as_str(), r["acked"].is_null()) {
            (Some("proc_push"), _) => "-",
            (_, true) => "open",
            (_, false) => "acked",
        };
        let _ = write!(
            out,
            "{}  {ts}  {who}  {}  {state}  {open}  {first}",
            r["seq"],
            text(&r["code"])
        );
        if let Some(e) = d["error"].as_str().filter(|_| matches!(state, "failed" | "rejected")) {
            let _ = write!(out, "  [{}]", e.lines().next().unwrap_or_default());
        }
        out.push('\n');
    }
    out.trim_end().to_owned()
}

/// The log line of each event (`logline::fleet`, the dashboard's Fleet
/// events line), times in UTC, a date line before each new day.
fn log(v: &Value) -> String {
    let mut days = Days::new(Zone::utc());
    let mut out = String::new();
    for e in v["events"].as_array().into_iter().flatten() {
        let e = FleetEvent {
            seq: Seq(e["seq"].as_u64().unwrap_or(0)),
            ts: Timestamp(e["ts"].as_i64().unwrap_or(0)),
            kind: text(&e["kind"]),
            v: e["v"].as_u64().and_then(|v| u32::try_from(v).ok()).unwrap_or(1),
            actor: text(&e["actor"]),
            agent: e["agent"].as_str().map(str::to_owned),
            payload: e["payload"].to_string(),
        };
        if let Some(day) = days.before(e.ts) {
            let _ = writeln!(out, "{day}");
        }
        let _ = writeln!(out, "{}", logline::fleet(&e, &Zone::utc()).text());
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_has_the_switches_and_one_line_per_agent() {
        let v = json!({"kill_switch": true, "fleet_budget": "12.50",
            "alert_cursor": {"seq": 9, "lag": 3}, "agents": [
            {"agent": "pm", "status": "held", "lag": 2, "running": 1, "latest": 2,
             "usage": {"cost": "0.40"}, "alerts": ["agent_down", "budget"]}
        ]});
        assert_eq!(
            table(&v),
            "kill switch on  fleet budget $12.50  alert lag 3\n\
             pm  held  lag 2  v1/v2  $0.40 24h  alerts agent_down,budget"
        );
        let none = json!({"kill_switch": false, "fleet_budget": null, "agents": []});
        assert!(
            table(&none).starts_with("kill switch off  fleet budget off  alert lag 0\nno agents.")
        );
    }

    #[test]
    fn children_print_one_line_each_and_say_when_there_is_none() {
        let v = json!({"agent": "pm", "children": [
            {"path": "pm/sub-12", "kind": "subsession", "context": "fork", "status": "running",
             "model": "m", "started_at": 1_767_225_600_000_i64, "steps": 3, "cost_micros": 400_000,
             "worktree": "/home/agent/.daffy/worktrees/sub-12"},
            {"path": "pm/lead", "kind": "subagent", "context": null, "status": "idle",
             "model": null, "started_at": 1_767_225_600_000_i64, "steps": 0, "cost_micros": 0,
             "worktree": null}
        ]});
        assert_eq!(
            children(&v),
            "pm/sub-12  subsession fork  running  m  2026-01-01 00:00 +00:00  3 steps  $0.40  \
             /home/agent/.daffy/worktrees/sub-12\n\
             pm/lead  subagent  idle  -  2026-01-01 00:00 +00:00  0 steps  $0.00"
        );
        assert_eq!(children(&json!({"agent": "pm", "children": []})), "pm has no children.");
    }

    #[test]
    fn a_childs_view_is_its_line_then_its_usage() {
        let v = json!({"path": "pm/sub-12", "kind": "subsession", "context": "fork",
            "status": "done", "model": "m", "started_at": 1_767_225_600_000_i64, "steps": 3,
            "cost_micros": 400_000, "usage": {"calls": 2, "cost": "0.40", "input_tokens": 10,
            "output_tokens": 5, "cache_read": 90, "cache_hit_rate": 0.9}});
        assert_eq!(
            child_view(&v),
            "pm/sub-12  subsession fork  done  m  2026-01-01 00:00 +00:00  3 steps  $0.40\n\
             24h: 2 calls  $0.40  10 in  5 out  cache hit 90%"
        );
    }

    #[test]
    fn alerts_print_the_delivery_and_the_first_line_of_each_text() {
        let v = json!({"alerts": [
            {"seq": 4, "ts": 1_767_225_600_000_i64, "agent": null, "code": "exe_api_down",
             "text": "a\nb", "delivery": {"state": "pushed", "error": null},
             "acked": {"at": 1, "by": "operator", "note": ""}},
            {"seq": 9, "ts": 1_767_225_600_000_i64, "agent": "pm", "code": "budget", "text": "c",
             "delivery": {"state": "failed", "error": "notify answered 400: invalid JSON\nmore"},
             "acked": null},
            {"seq": 11, "ts": 1_767_225_600_000_i64, "kind": "proc_push", "agent": "proc:nightly",
             "code": "failed", "text": "run 3: boom", "delivery": {"state": "quiet", "error": null},
             "acked": null}
        ]});
        assert_eq!(
            alerts(&v, "none"),
            "4  2026-01-01 00:00 +00:00  fleet  exe_api_down  pushed  acked  a\n\
             9  2026-01-01 00:00 +00:00  pm  budget  failed  open  c  [notify answered 400: invalid JSON]\n\
             11  2026-01-01 00:00 +00:00  proc:nightly  failed  quiet  -  run 3: boom"
        );
        assert_eq!(alerts(&json!({"alerts": []}), "none"), "none");
    }

    #[test]
    fn the_upstream_is_shown_when_a_call_reported_one() {
        let v = json!({"kill_switch": false, "fleet_budget": null,
            "alert_cursor": {"seq": 0, "lag": 0}, "agents": [
            {"agent": "pm", "status": "idle", "lag": 0, "running": 1, "latest": 1,
             "usage": {"cost": "0.10"}, "upstream": "Anthropic", "alerts": []},
            {"agent": "qa", "status": "idle", "lag": 0, "running": 1, "latest": 1,
             "usage": {"cost": "0.00"}, "alerts": []}
        ]});
        assert_eq!(
            table(&v),
            "kill switch off  fleet budget off  alert lag 0\n\
             pm  idle  lag 0  v1/v1  $0.10 24h  upstream Anthropic  alerts -\n\
             qa  idle  lag 0  v1/v1  $0.00 24h  alerts -"
        );
        let one = json!({"agent": "pm", "status": "idle", "vm": "running", "last_contact": 0,
            "agent_seq": 1, "replicated_seq": 1, "lag": 0, "running": 1, "latest": 1,
            "started": {"ts": 0}, "usage": {"calls": 1, "cost": "0.10", "input_tokens": 1,
            "output_tokens": 1, "cache_hit_rate": 0.5}, "upstream": "Anthropic", "alerts": []});
        let view = view(&one);
        assert!(view.contains("\nupstream Anthropic\n"), "{view}");
        let child = json!({"path": "pm/sub-1", "kind": "subsession", "context": "fresh",
            "status": "running", "model": "m", "upstream": "Bedrock",
            "started_at": 1_767_225_600_000_i64, "steps": 1, "cost_micros": 0});
        let line = child_line(&child);
        assert!(line.ends_with("  upstream Bedrock"), "{line}");
    }
}
