//! The meta fields (`core/procedure.md`, "Meta fields"), with their
//! defaults, and [`MetaError`]: one problem with a header, at a line and
//! column.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::literal::Pos;
use crate::fleet::AgentName;
use crate::units;

/// A procedure's `meta`, with the defaults applied. Its JSON is the
/// `meta` column of `procedure_versions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    /// `[a-z0-9-]+`, at most [`MAX_NAME`] bytes; the name it is saved under.
    pub name: String,
    /// One line for lists and the dashboard.
    pub description: String,
    pub trigger: Trigger,
    pub limits: Limits,
    pub vm: Vm,
    pub on_lost: OnLost,
    pub notify: Notify,
}

/// The longest procedure name.
pub const MAX_NAME: usize = 40;

/// Whether `name` can be a procedure's: `[a-z0-9-]+`, at most [`MAX_NAME`].
#[must_use]
pub fn is_name(name: &str) -> bool {
    name.len() <= MAX_NAME && AgentName::is_valid(name)
}

/// The triggers besides manual (`core/procedure.md`, "Triggers").
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Trigger {
    pub schedule: Vec<Schedule>,
    /// Agents that may start a run with `fleet.proc_run`.
    pub agents: Vec<AgentName>,
    /// Whether the trigger URL starts runs.
    pub url: bool,
    pub fleet: Vec<FleetTrigger>,
    pub slack: Vec<SlackTrigger>,
}

/// One entry of `trigger.schedule`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    /// 5 fields: minute, hour, day of month, month, day of week.
    pub cron: String,
    /// An IANA zone; default `UTC`.
    pub tz: String,
    /// Whether a missed fire runs once when fleetd is back.
    pub catch_up: bool,
}

/// The `fleet_events` kinds a `trigger.fleet` entry may name.
pub const FLEET_KINDS: [&str; 9] = [
    "alert",
    "alert_acked",
    "agent_held",
    "agent_released",
    "agent_stopped",
    "agent_started",
    "definition_saved",
    "kill_switch_cleared",
    "run_ended",
];

/// One entry of `trigger.fleet`: a `fleet_events` row it matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetTrigger {
    /// One of [`FLEET_KINDS`].
    pub kind: String,
    /// An alert's code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// The row's agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentName>,
    /// A `run_ended`'s procedure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub procedure: Option<String>,
}

/// One entry of `trigger.slack`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackTrigger {
    /// The agent whose Slack app gets the message.
    pub agent: AgentName,
    /// A Slack conversation id (`C…`).
    pub channel: String,
    /// A regex the text must match; none matches every message.
    #[serde(rename = "match", default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
}

/// `limits`: they only narrow what the fleet allows (K8).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    /// Wall time of a run from its first pass's start.
    #[serde(with = "units::duration")]
    pub timeout: Duration,
    /// Model spend of one run in USD.
    pub cost: f64,
    /// Calls in flight at once.
    pub parallel: u32,
    /// Calls in one epoch of a run.
    pub max_calls: u32,
    /// Runs of this procedure past `queued` at once.
    pub concurrency: u32,
    /// Queued runs.
    pub queue_max: u32,
    /// Passes of one run.
    pub max_passes: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(3600),
            cost: 1.0,
            parallel: 4,
            max_calls: 200,
            concurrency: 1,
            queue_max: 10,
            max_passes: 3,
        }
    }
}

/// `vm`: the run VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vm {
    /// One of `daffy.fleet.proc.sizes`; `default` passes no size.
    pub size: String,
}

impl Default for Vm {
    fn default() -> Self {
        Self { size: "default".into() }
    }
}

/// What a lost pass does (`fleetd/procedures.md`, "Lost passes").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnLost {
    #[default]
    Resume,
    Restart,
    Fail,
}

/// Who hears of a run that ends, per end status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notify {
    pub succeeded: Vec<Target>,
    pub failed: Vec<Target>,
    pub cancelled: Vec<Target>,
}

impl Default for Notify {
    fn default() -> Self {
        Self { succeeded: Vec::new(), failed: vec![Target::Operator], cancelled: Vec::new() }
    }
}

/// A `notify` target: `operator` or `agent:<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Target {
    Operator,
    Agent(AgentName),
}

impl TryFrom<String> for Target {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        if s == "operator" {
            return Ok(Self::Operator);
        }
        s.strip_prefix("agent:")
            .and_then(|n| AgentName::parse(n).ok())
            .map(Self::Agent)
            .ok_or_else(|| format!("{s:?} is not operator or agent:<name>"))
    }
}

impl From<Target> for String {
    fn from(t: Target) -> Self {
        match t {
            Target::Operator => "operator".into(),
            Target::Agent(name) => format!("agent:{name}"),
        }
    }
}

/// One problem with a procedure file's header. Prints as
/// `meta.<field>: <line>:<col>: <problem>. Valid: <valid>.`; the field is
/// left out for the literal as a whole, the valid part when it is `None`.
/// A problem with the script has field [`SCRIPT`](super::script::SCRIPT)
/// and prints as `script: <line>:<col>: ...`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaError {
    /// Dotted, for example `limits.parallel` or `trigger.schedule[0].cron`;
    /// empty for the header or the literal as a whole.
    pub field: String,
    pub line: u32,
    pub col: u32,
    /// What is wrong.
    pub problem: String,
    /// The valid values or an example.
    pub valid: Option<String>,
}

impl MetaError {
    pub(crate) fn new(
        field: &str,
        pos: Pos,
        problem: impl Into<String>,
        valid: Option<String>,
    ) -> Self {
        Self {
            field: field.to_owned(),
            line: pos.line,
            col: pos.col,
            problem: problem.into(),
            valid,
        }
    }

    /// Where it is.
    #[must_use]
    pub fn pos(&self) -> Pos {
        Pos { line: self.line, col: self.col }
    }
}

impl fmt::Display for MetaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.field == super::script::SCRIPT {
            f.write_str(super::script::SCRIPT)?;
        } else {
            f.write_str("meta")?;
            if !self.field.is_empty() {
                write!(f, ".{}", self.field)?;
            }
        }
        write!(f, ": {}:{}: {}", self.line, self.col, self.problem)?;
        if !self.problem.ends_with(['.', '?']) {
            f.write_str(".")?;
        }
        if let Some(valid) = &self.valid {
            write!(f, " Valid: {valid}.")?;
        }
        Ok(())
    }
}

impl std::error::Error for MetaError {}

/// Every error, one line each.
#[must_use]
pub fn render(errors: &[MetaError]) -> String {
    let mut out = String::new();
    for e in errors {
        out.push_str(&e.to_string());
        out.push('\n');
    }
    out
}
