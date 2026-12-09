//! `daffy proc` (`fleetd/procedures.md`, "Commands"): each command is
//! one request on fleetd's control socket. fleetd does the checks and the
//! diff; this module reads the file and prints the answer. Times print in
//! UTC; a run prints as its number.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Subcommand;
use daffy_core::Timestamp;
use daffy_core::control::ErrorBody;
use daffy_core::timefmt::{self, Zone};
use daffy_core::units::{Usd, format_duration};
use serde_json::{Value, json};

use crate::client::Remote;
use crate::def::{log, read, saved, str_of};
use crate::fleet::FleetClient;
use crate::output::{Ctx, Output, WithData};
use crate::proc_logs;

/// What [`read`] asks for when the file is missing.
const PROC_FILE: &str = "give the path of the procedure (a .js file)";

#[derive(Subcommand)]
pub enum ProcCommand {
    /// Add a procedure with the file as version 1 (a deleted name comes back, its next version)
    Add {
        /// The procedure's name: [a-z0-9-]+, the file's meta name
        name: String,
        /// The procedure file (JS)
        file: PathBuf,
        /// Why; 'daffy proc log' shows it
        #[arg(short = 'm', long = "message", value_name = "COMMENT", default_value = "")]
        comment: String,
    },
    /// Save the file as the procedure's next version
    Push {
        name: String,
        file: PathBuf,
        #[arg(short = 'm', long = "message", value_name = "COMMENT", default_value = "")]
        comment: String,
    },
    /// Print a version's text (default: the latest)
    Show {
        name: String,
        #[arg(long, value_name = "N")]
        version: Option<u64>,
    },
    /// List a procedure's versions
    Log { name: String },
    /// Print the changed meta fields and a line diff of two versions
    Diff { name: String, a: u64, b: u64 },
    /// Save version N's text as the next version
    Revert {
        name: String,
        /// The version whose text to save again
        version: u64,
        #[arg(short = 'm', long = "message", value_name = "COMMENT", default_value = "")]
        comment: String,
    },
    /// Delete a procedure: no triggers, no new runs; its versions and runs stay
    Rm { name: String },
    /// List the procedures
    Ls,
    /// Let triggers start runs of a procedure
    Enable { name: String },
    /// Stop triggers from starting runs of a procedure
    Disable { name: String },
    /// List runs, newest first
    Runs {
        /// Only this procedure's
        name: Option<String>,
        /// Only runs in this status (queued, starting, running, succeeded, failed, cancelled)
        #[arg(long, value_name = "S")]
        status: Option<String>,
        #[arg(long, value_name = "N", default_value_t = 20)]
        limit: usize,
    },
    /// Print a run and its journal
    Status { run: u64 },
    /// Print a run's console lines
    Logs {
        run: u64,
        /// Keep printing new lines until the run ends
        #[arg(long)]
        follow: bool,
    },
    /// Start a run of a procedure's latest version; print its number
    Run {
        name: String,
        /// The run's input.args, a JSON value (default {})
        #[arg(long, value_name = "JSON", conflicts_with = "args_file")]
        args: Option<String>,
        /// Read input.args from a JSON file
        #[arg(long, value_name = "FILE")]
        args_file: Option<PathBuf>,
        /// Wait for the run to end; print its result (exit 1 when it failed or was cancelled)
        #[arg(long)]
        wait: bool,
    },
    /// Manage the tokens of a procedure's trigger URL
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Set a procedure's caps (operator only); with no flag, print them
    Cap {
        name: String,
        /// Its model spend over a rolling 24 h, every run together: USD, or off
        #[arg(long, value_name = "USD|off")]
        daily: Option<String>,
        /// The models its agent calls may use: ids separated by commas, or any
        #[arg(long, value_name = "M,...|any", value_delimiter = ',')]
        models: Option<Vec<String>>,
    },
    /// Cancel a run that has not ended
    Cancel {
        run: u64,
        /// Why; the run's error message
        #[arg(long, value_name = "TEXT", default_value = "")]
        reason: String,
    },
    /// Queue a failed or cancelled run again: a new pass replays its journal
    Resume { run: u64 },
    /// Start a new run from a finished one: calls before --at are copied, the rest run fresh
    Fork {
        run: u64,
        /// The first call that runs fresh (1 to the parent's last call + 1)
        #[arg(long, value_name = "N")]
        at: u32,
        /// Run this version of the procedure (default: the parent's)
        #[arg(long, value_name = "V")]
        version: Option<u64>,
    },
}

#[derive(Subcommand)]
pub enum TokenCommand {
    /// Add a token for POST /proc/<name> on the public port; print it, once
    Add { name: String },
    /// List a procedure's tokens by prefix
    Ls { name: String },
    /// Revoke the token with this prefix
    Rm { name: String, prefix: String },
}

impl ProcCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Add { .. } => "proc add",
            Self::Push { .. } => "proc push",
            Self::Show { .. } => "proc show",
            Self::Log { .. } => "proc log",
            Self::Diff { .. } => "proc diff",
            Self::Revert { .. } => "proc revert",
            Self::Rm { .. } => "proc rm",
            Self::Ls => "proc ls",
            Self::Enable { .. } => "proc enable",
            Self::Disable { .. } => "proc disable",
            Self::Runs { .. } => "proc runs",
            Self::Status { .. } => "proc status",
            Self::Logs { .. } => "proc logs",
            Self::Run { .. } => "proc run",
            Self::Token { command: TokenCommand::Add { .. } } => "proc token add",
            Self::Token { command: TokenCommand::Ls { .. } } => "proc token ls",
            Self::Token { command: TokenCommand::Rm { .. } } => "proc token rm",
            Self::Cancel { .. } => "proc cancel",
            Self::Cap { .. } => "proc cap",
            Self::Resume { .. } => "proc resume",
            Self::Fork { .. } => "proc fork",
        }
    }
}

/// Runs `command` against fleetd. `None`: it wrote its output as it went.
pub fn execute(
    command: &ProcCommand,
    fleet: &FleetClient,
    ctx: &mut Ctx<'_>,
) -> anyhow::Result<Option<Output>> {
    match command {
        ProcCommand::Logs { run, follow } => proc_logs::logs(fleet, *run, *follow, ctx),
        command => one(command, fleet, ctx).map(Some),
    }
}

/// A command that prints one answer.
fn one(command: &ProcCommand, fleet: &FleetClient, ctx: &mut Ctx<'_>) -> anyhow::Result<Output> {
    let quiet = |v: Value| Ok(Output::new(v, String::new()));
    match command {
        ProcCommand::Add { name, file, comment } => {
            let args = json!({ "name": name, "text": read(file, PROC_FILE)?, "comment": comment });
            saved(fleet.call("proc_add", args)?, ctx)
        }
        ProcCommand::Push { name, file, comment } => {
            let args = json!({ "name": name, "text": read(file, PROC_FILE)?, "comment": comment });
            saved(fleet.call("proc_push", args)?, ctx)
        }
        ProcCommand::Revert { name, version, comment } => {
            let args = json!({ "name": name, "version": version, "comment": comment });
            saved(fleet.call("proc_revert", args)?, ctx)
        }
        ProcCommand::Show { name, version } => {
            let v = fleet.call("proc_show", json!({ "name": name, "version": version }))?;
            let text = str_of(&v, "text").trim_end_matches('\n').to_owned();
            Ok(Output::new(v, text))
        }
        ProcCommand::Log { name } => {
            let v = fleet.call("proc_log", json!({ "name": name }))?;
            let human = log(&v);
            Ok(Output::new(v, human))
        }
        ProcCommand::Diff { name, a, b } => {
            let v = fleet.call("proc_diff", json!({ "name": name, "a": a, "b": b }))?;
            let fields = words(&v["fields"], ", ");
            let fields = if fields.is_empty() { "none".into() } else { fields };
            let human = format!("meta: {fields}\n{}", str_of(&v, "diff"));
            Ok(Output::new(v, human.trim_end().to_owned()))
        }
        ProcCommand::Rm { name } => quiet(fleet.call("proc_rm", json!({ "name": name }))?),
        ProcCommand::Enable { name } => quiet(fleet.call("proc_enable", json!({ "name": name }))?),
        ProcCommand::Disable { name } => {
            quiet(fleet.call("proc_disable", json!({ "name": name }))?)
        }
        ProcCommand::Ls => {
            let v = fleet.call("proc_ls", json!({}))?;
            let human = ls(&v);
            Ok(Output::new(v, human))
        }
        ProcCommand::Runs { name, status, limit } => {
            let args = json!({ "name": name, "status": status, "limit": limit });
            let v = fleet.call("proc_runs", args)?;
            let human = runs(&v);
            Ok(Output::new(v, human))
        }
        ProcCommand::Status { run } => {
            let v = fleet.call("proc_status", json!({ "run": run }))?;
            let human = status(&v);
            Ok(Output::new(v, human))
        }
        ProcCommand::Run { name, args, args_file, wait } => {
            let args = run_args(args.as_deref(), args_file.as_deref())?;
            let v = fleet.call("proc_run", json!({ "name": name, "args": args }))?;
            let run = v["run"].as_u64().unwrap_or_default();
            if *wait { wait_for(fleet, run) } else { Ok(Output::new(v, run.to_string())) }
        }
        ProcCommand::Cap { name, daily, models } => {
            let args = json!({ "name": name, "daily": daily, "models": models });
            let v = fleet.call("proc_cap", args)?;
            if daily.is_some() || models.is_some() { quiet(v) } else { Ok(caps(v)) }
        }
        ProcCommand::Cancel { run, reason } => {
            quiet(fleet.call("proc_cancel", json!({ "run": run, "reason": reason }))?)
        }
        ProcCommand::Logs { .. } => unreachable!("execute streams it"),
        ProcCommand::Token { command } => token(command, fleet),
        ProcCommand::Resume { run } => quiet(fleet.call("proc_resume", json!({ "run": run }))?),
        ProcCommand::Fork { run, at, version } => {
            let args = json!({ "run": run, "at": at, "version": version });
            let v = fleet.call("proc_fork", args)?;
            let human = v["run"].to_string();
            Ok(Output::new(v, human))
        }
    }
}

/// `daffy proc token add|ls|rm`.
fn token(command: &TokenCommand, fleet: &FleetClient) -> anyhow::Result<Output> {
    match command {
        TokenCommand::Add { name } => {
            let v = fleet.call("proc_token_add", json!({ "name": name }))?;
            let token = str_of(&v, "token").to_owned();
            Ok(Output::new(v, token))
        }
        TokenCommand::Ls { name } => {
            let v = fleet.call("proc_token_ls", json!({ "name": name }))?;
            let human = tokens(&v);
            Ok(Output::new(v, human))
        }
        TokenCommand::Rm { name, prefix } => {
            let v = fleet.call("proc_token_rm", json!({ "name": name, "prefix": prefix }))?;
            Ok(Output::new(v, String::new()))
        }
    }
}

/// `<prefix>  <created>  <by>  [revoked <time>]` per token.
fn tokens(v: &Value) -> String {
    let all = v["tokens"].as_array().cloned().unwrap_or_default();
    if all.is_empty() {
        return format!("no tokens. Add one with daffy proc token add {}.", str_of(v, "procedure"));
    }
    let line = |t: &Value| {
        let mut l = format!(
            "{}  {}  {}",
            str_of(t, "prefix"),
            time(&t["created_at"]),
            str_of(t, "created_by")
        );
        if !t["revoked_at"].is_null() {
            let _ = write!(l, "  revoked {}", time(&t["revoked_at"]));
        }
        l
    };
    all.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// The run's `input.args`: `--args`, `--args-file`'s text, or `{}`.
fn run_args(args: Option<&str>, file: Option<&Path>) -> anyhow::Result<Value> {
    let text = match (args, file) {
        (Some(text), _) => text.to_owned(),
        (None, Some(file)) => read(file, "give the path of a JSON file")?,
        (None, None) => return Ok(json!({})),
    };
    serde_json::from_str(&text).map_err(|e| {
        let hint = Some("--args takes one JSON value, e.g. '{\"day\": \"mon\"}'".into());
        Remote(ErrorBody::new("invalid", format!("--args is not JSON: {e}"), hint)).into()
    })
}

/// How often `--wait` asks for the run's status.
const POLL: Duration = Duration::from_millis(200);

/// `--wait`: polls the run until it ends. Its result JSON, or
/// `run_failed` / `run_cancelled` (exit 1) with its error.
fn wait_for(fleet: &FleetClient, run: u64) -> anyhow::Result<Output> {
    loop {
        let v = fleet.call("proc_status", json!({ "run": run }))?;
        let r = &v["run"];
        let data = json!({
            "run": run,
            "status": r["status"],
            "result": r["result"],
            "error_code": r["error_code"],
            "error": r["error"],
        });
        match str_of(r, "status") {
            "succeeded" => return Ok(Output::new(data, r["result"].to_string())),
            status @ ("failed" | "cancelled") => {
                let code = if status == "failed" { "run_failed" } else { "run_cancelled" };
                let message = format!(
                    "run {run} {status}: {}: {}",
                    str_of(r, "error_code"),
                    str_of(r, "error")
                );
                let hint = Some(format!("'daffy proc status {run}' shows its journal"));
                return Err(WithData(ErrorBody::new(code, message, hint), data).into());
            }
            _ => std::thread::sleep(POLL),
        }
    }
}

/// `daily_cost: $<usd>|none` and `models: <m, ...>|any`.
fn caps(v: Value) -> Output {
    let daily = v["daily_cost"].as_str().map_or_else(|| "none".into(), |d| format!("${d}"));
    let models = if v["models"].is_null() { "any".into() } else { words(&v["models"], ", ") };
    let human = format!("daily_cost: {daily}\nmodels: {models}");
    Output::new(v, human)
}

/// The strings of a JSON list, joined by `sep`.
fn words(v: &Value, sep: &str) -> String {
    let all: Vec<&str> = v.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    all.join(sep)
}

fn time(v: &Value) -> String {
    v.as_i64().map_or_else(|| "-".into(), |t| timefmt::absolute(Timestamp(t), &Zone::utc()))
}

/// `ended_at - started_at`, or `-` before the run ends.
fn duration(started: &Value, ended: &Value) -> String {
    match (started.as_i64(), ended.as_i64()) {
        (Some(s), Some(e)) => {
            format_duration(Duration::from_millis(u64::try_from(e - s).unwrap_or_default()))
        }
        _ => "-".into(),
    }
}

/// `<name>  v<n>  enabled|disabled  <triggers>  <last status> <time>`,
/// then `  next <time>` when its schedule fires next.
fn ls(v: &Value) -> String {
    let all = v["procedures"].as_array().cloned().unwrap_or_default();
    if all.is_empty() {
        return "no procedures. Add one with daffy proc add <name> <file>.".into();
    }
    let mut out = String::new();
    for p in &all {
        let triggers = words(&p["triggers"], ",");
        let triggers = if triggers.is_empty() { "manual".into() } else { triggers };
        let last = &p["last_run"];
        let last = if last.is_null() {
            "-".to_owned()
        } else {
            format!("{} {}", str_of(last, "status"), time(&last["queued_at"]))
        };
        let state = if p["enabled"] == json!(true) { "enabled" } else { "disabled" };
        let next = if p["next_fire"].is_null() {
            String::new()
        } else {
            format!("  next {}", time(&p["next_fire"]))
        };
        let _ = writeln!(
            out,
            "{}  v{}  {state}  {triggers}  {last}{next}",
            str_of(p, "name"),
            p["version"]["version"]
        );
    }
    out.trim_end().to_owned()
}

/// `<id>  <name> v<n>  <trigger>  <status>  <queued>  <duration>  $<cost>`.
fn run_line(r: &Value) -> String {
    format!(
        "{}  {} v{}  {}  {}  {}  {}  ${}",
        r["run"],
        str_of(r, "procedure"),
        r["version"],
        str_of(r, "trigger"),
        str_of(r, "status"),
        time(&r["queued_at"]),
        duration(&r["started_at"], &r["ended_at"]),
        Usd(r["cost_micros"].as_u64().unwrap_or(0)),
    )
}

fn runs(v: &Value) -> String {
    let all = v["runs"].as_array().cloned().unwrap_or_default();
    if all.is_empty() {
        return "no runs.".into();
    }
    all.iter().map(run_line).collect::<Vec<_>>().join("\n")
}

/// `name: value` lines, then `<n>  <kind>  <name>  <state>  <outcome>
/// <duration>` per call.
fn status(v: &Value) -> String {
    let r = &v["run"];
    let mut out = String::new();
    let _ = writeln!(out, "run: {}", r["run"]);
    let _ = writeln!(out, "procedure: {} v{}", str_of(r, "procedure"), r["version"]);
    let _ = writeln!(out, "trigger: {} ({})", str_of(r, "trigger"), str_of(r, "actor"));
    let _ = writeln!(out, "status: {}", str_of(r, "status"));
    if let Some(code) = r["error_code"].as_str() {
        let _ = writeln!(out, "error: {code}: {}", str_of(r, "error"));
    }
    if let Some(parent) = r["parent_run"].as_u64() {
        let _ = writeln!(out, "fork of: run {parent} at call {}", r["fork_at"]);
    }
    let _ = writeln!(out, "epoch: {}", r["epoch"]);
    let _ = writeln!(out, "queued: {}", time(&r["queued_at"]));
    let _ = writeln!(out, "started: {}", time(&r["started_at"]));
    let _ = writeln!(out, "ended: {}", time(&r["ended_at"]));
    let _ = writeln!(out, "cost: ${}", Usd(r["cost_micros"].as_u64().unwrap_or(0)));
    if !r["result"].is_null() {
        let _ = writeln!(out, "result: {}", r["result"]);
    }
    for c in v["journal"].as_array().into_iter().flatten() {
        let _ = writeln!(
            out,
            "{}  {}  {}  {}  {}  {}",
            c["n"],
            str_of(c, "kind"),
            str_of(c, "name"),
            str_of(c, "state"),
            c["outcome"].as_str().unwrap_or("-"),
            duration(&c["started_at"], &c["ended_at"]),
        );
    }
    out.trim_end().to_owned()
}
