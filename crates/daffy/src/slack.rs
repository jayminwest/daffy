//! `daffy slack` (`fleetd/slack.md`, "Commands"): each command is a request
//! on fleetd's control socket. fleetd talks to Slack and exe.dev; this
//! module reads the token and prints the answers.

use std::fmt::Write as _;
use std::io::BufRead;
use std::time::Duration;

use clap::Subcommand;
use daffy_core::Timestamp;
use daffy_core::timefmt::{self, Zone};
use serde_json::{Value, json};

use crate::fleet::FleetClient;
use crate::output::{Ctx, Output};

/// `daffy slack add` waits this long for the click: fleetd's 30 min, and
/// a margin for its answer.
const ADD_WAIT: Duration = Duration::from_mins(31);

#[derive(Subcommand)]
pub enum SlackCommand {
    /// Store the Slack configuration refresh token, read from stdin
    ConfigToken,
    /// Make the agent's Slack app and print its install link
    Add {
        /// The agent's name
        agent: String,
        /// The bot's name in Slack [default: the agent's name]
        #[arg(long)]
        name: Option<String>,
    },
    /// Per agent: the app, its state, the last event and the queue
    Status,
}

impl SlackCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::ConfigToken => "slack config-token",
            Self::Add { .. } => "slack add",
            Self::Status => "slack status",
        }
    }
}

/// Runs `command` against fleetd.
pub fn execute(
    command: &SlackCommand,
    fleet: &FleetClient,
    input: &mut dyn BufRead,
    ctx: &mut Ctx<'_>,
) -> anyhow::Result<Output> {
    match command {
        SlackCommand::ConfigToken => {
            let prompt = "Paste the configuration refresh token, then Enter (it is not shown):";
            let token = crate::secret::read_line(input, ctx, prompt)?;
            fleet.call("slack_config_token", json!({ "token": token.trim() }))?;
            Ok(Output::new(json!({}), String::new()))
        }
        SlackCommand::Add { agent, name } => {
            let v = fleet.call("slack_add", json!({ "agent": agent, "name": name }))?;
            let Some(url) = v["url"].as_str() else {
                let message = v["message"].as_str().unwrap_or_default().to_owned();
                return Ok(Output::new(v, message));
            };
            ctx.notice(&format!(
                "Open this link in a browser and click Allow (it works once, for 30 min):\n{url}"
            ))?;
            let done = fleet.waiting(ADD_WAIT).call("slack_wait", json!({ "agent": agent }))?;
            let message = done["message"].as_str().unwrap_or_default().to_owned();
            Ok(Output::new(done, message))
        }
        SlackCommand::Status => {
            let v = fleet.call("slack_status", json!({}))?;
            let human = status(&v);
            Ok(Output::new(v, human))
        }
    }
}

/// `<agent>  <app>  <state>  bot <id>  last event <time>  queue <n>  bad signatures <n>`.
fn status(v: &Value) -> String {
    let apps = v["apps"].as_array().cloned().unwrap_or_default();
    if apps.is_empty() {
        return "no Slack apps. Add one with daffy slack add <agent>.".into();
    }
    let utc = Zone::utc();
    let mut out = String::new();
    for a in &apps {
        let s = |k: &str| a[k].as_str().unwrap_or("-").to_owned();
        let last = a["last_event"]
            .as_i64()
            .map_or_else(|| "never".to_owned(), |t| timefmt::absolute(Timestamp(t), &utc));
        let _ = writeln!(
            out,
            "{}  {}  {}  bot {}  last event {last}  queue {}  bad signatures {}",
            s("agent"),
            s("app_id"),
            s("state"),
            s("bot_user_id"),
            a["queue"],
            a["bad_signatures"],
        );
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_prints_one_line_per_app() {
        let v = json!({"apps": [
            {"agent": "a", "app_id": "A1", "state": "registered", "bot_user_id": "UB1",
             "last_event": 1_767_225_600_000_i64, "queue": 2, "bad_signatures": 0},
            {"agent": "b", "app_id": "A2", "state": "created", "bot_user_id": null,
             "last_event": null, "queue": 0, "bad_signatures": 1}
        ]});
        assert_eq!(
            status(&v),
            "a  A1  registered  bot UB1  last event 2026-01-01 00:00 +00:00  queue 2  bad signatures 0\n\
             b  A2  created  bot -  last event never  queue 0  bad signatures 1"
        );
        assert!(status(&json!({"apps": []})).starts_with("no Slack apps"));
    }
}
