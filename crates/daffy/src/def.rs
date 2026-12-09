//! `daffy def` (`fleetd/definitions.md`, "Commands"): each command is one
//! request on fleetd's control socket. fleetd does the checks, the stamp
//! and the diff; this module reads the file and prints the answer.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use daffy_core::timefmt::{self, Zone};
use daffy_core::{Error, Timestamp};
use serde_json::{Value, json};

use crate::fleet::FleetClient;
use crate::output::{Ctx, Output};

#[derive(Subcommand)]
pub enum DefCommand {
    /// Add an agent and its definition as version 1
    Add {
        /// The agent's name (also its VM's name), or a subagent's <agent>/<name>
        agent: String,
        /// The definition (TOML)
        file: PathBuf,
    },
    /// Save a new version of an agent's definition
    Push {
        agent: String,
        /// The definition (TOML); fleetd sets its `version`
        file: PathBuf,
        /// Why; 'daffy def log' shows it
        #[arg(short = 'm', long = "message", value_name = "COMMENT", default_value = "")]
        comment: String,
    },
    /// Print a version's text (default: the latest)
    Show {
        agent: String,
        #[arg(long, value_name = "N")]
        version: Option<u64>,
    },
    /// List an agent's versions
    Log { agent: String },
    /// Print the changed fields and a line diff of two versions
    Diff { agent: String, a: u64, b: u64 },
    /// Save version N's text as a new version
    Revert {
        agent: String,
        /// The version whose text to save again
        version: u64,
        #[arg(short = 'm', long = "message", value_name = "COMMENT", default_value = "")]
        comment: String,
    },
}

impl DefCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Add { .. } => "def add",
            Self::Push { .. } => "def push",
            Self::Show { .. } => "def show",
            Self::Log { .. } => "def log",
            Self::Diff { .. } => "def diff",
            Self::Revert { .. } => "def revert",
        }
    }
}

/// Runs `command` against fleetd.
pub fn execute(
    command: &DefCommand,
    fleet: &FleetClient,
    ctx: &mut Ctx<'_>,
) -> anyhow::Result<Output> {
    match command {
        DefCommand::Add { agent, file } => {
            let text = read(file, DEF_FILE)?;
            saved(fleet.call("def_add", json!({ "agent": agent, "text": text }))?, ctx)
        }
        DefCommand::Push { agent, file, comment } => {
            let text = read(file, DEF_FILE)?;
            let args = json!({ "agent": agent, "text": text, "comment": comment });
            saved(fleet.call("def_push", args)?, ctx)
        }
        DefCommand::Revert { agent, version, comment } => {
            let args = json!({ "agent": agent, "version": version, "comment": comment });
            saved(fleet.call("def_revert", args)?, ctx)
        }
        DefCommand::Show { agent, version } => {
            let v = fleet.call("def_show", json!({ "agent": agent, "version": version }))?;
            let text = str_of(&v, "text").trim_end_matches('\n').to_owned();
            Ok(Output::new(v, text))
        }
        DefCommand::Log { agent } => {
            let v = fleet.call("def_log", json!({ "agent": agent }))?;
            let human = log(&v);
            Ok(Output::new(v, human))
        }
        DefCommand::Diff { agent, a, b } => {
            let v = fleet.call("def_diff", json!({ "agent": agent, "a": a, "b": b }))?;
            let fields: Vec<&str> = v["fields"]
                .as_array()
                .map(|f| f.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let fields = if fields.is_empty() { "none".into() } else { fields.join(", ") };
            let human = format!("fields: {fields}\n{}", str_of(&v, "diff"));
            Ok(Output::new(v, human.trim_end().to_owned()))
        }
    }
}

/// What [`read`] asks for when a definition file is missing.
const DEF_FILE: &str = "give the path of the definition (TOML)";

/// The file's text; a file that cannot be read is `not_found` (with
/// `missing` as its hint) or `invalid`.
pub(crate) fn read(path: &Path, missing: &str) -> Result<String, Error> {
    std::fs::read_to_string(path).map_err(|e| {
        let shown = path.display();
        if e.kind() == std::io::ErrorKind::NotFound {
            Error::NotFound { what: format!("file {shown}"), hint: Some(missing.into()) }
        } else {
            Error::Invalid {
                message: format!("cannot read {shown}: {e}"),
                hint: Some("give a readable UTF-8 file".into()),
            }
        }
    })
}

pub(crate) fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

/// A save prints the version's label; a save of the latest text says so.
pub(crate) fn saved(v: Value, ctx: &mut Ctx<'_>) -> anyhow::Result<Output> {
    if let Some(w) = v["warning"].as_str() {
        ctx.warn(w)?;
    }
    if v["added"] == json!(false) {
        ctx.info(&format!("no change: the text equals {}", str_of(&v, "label")))?;
    }
    let label = str_of(&v, "label").to_owned();
    Ok(Output::new(v, label))
}

/// `v<n>  <time>  <by>  <comment>`, one line per version, oldest first;
/// `  (running)` after the version the agent runs, when the answer has
/// `running`. Also `daffy proc log`'s.
pub(crate) fn log(v: &Value) -> String {
    let mut out = String::new();
    let utc = Zone::utc();
    for m in v["versions"].as_array().into_iter().flatten() {
        let at = Timestamp(m["saved_at"].as_i64().unwrap_or_default());
        let line = format!(
            "v{}  {}  {}  {}",
            m["version"],
            timefmt::absolute(at, &utc),
            str_of(m, "saved_by"),
            str_of(m, "comment"),
        );
        let running = if m["version"] == v["running"] { "  (running)" } else { "" };
        let _ = writeln!(out, "{}{running}", line.trim_end());
    }
    out.lines().map(str::trim_end).collect::<Vec<_>>().join("\n")
}
