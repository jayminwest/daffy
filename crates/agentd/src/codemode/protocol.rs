//! The JSON lines between agentd and `agentd codemode` (`core/codemode.md`,
//! "Process"): one object per line, its one key the kind of line.

use std::io::{BufRead, Write};

use daffy_core::Hash;
use daffy_core::codemode::{CallOutcome, gateway};
use daffy_core::procedure::journal::CallKind;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// A line from agentd to the child.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ToChild {
    /// The first line, and only the first.
    Start(Start),
    /// The answer to one call.
    Result(Answer),
    /// A procedure's answer to one call (`core/procedure.md`, "The runner").
    Answer(ProcAnswer),
    /// A procedure's step `n` runs its `fn` now: its entry is `Started`.
    RunStep(RunStep),
}

/// The answer to call `n` of a procedure: `outcome` is `ok` (the promise
/// resolves with `value`) or an error code (it rejects with a `ProcError`
/// of that code and `value` as its message). `ended_at` is the run clock
/// from then on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcAnswer {
    pub n: u32,
    pub outcome: String,
    pub value: Value,
    pub ended_at: i64,
}

/// Step `n` runs its `fn`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunStep {
    pub n: u32,
}

/// What a procedure's child reads after its start line.
#[derive(Debug, Clone, PartialEq)]
pub enum ProcIn {
    Answer(ProcAnswer),
    RunStep(u32),
}

impl ProcIn {
    /// The call it is about.
    #[must_use]
    pub fn n(&self) -> u32 {
        match self {
            Self::Answer(a) => a.n,
            Self::RunStep(n) => *n,
        }
    }
}

/// A line from the child to agentd.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum FromChild {
    Call(Call),
    Log(Log),
    /// A procedure's step ended: its `fn`'s value, or its error.
    StepDone(StepDone),
    /// The last line: the child exits after it.
    Done(Done),
}

/// What the script runs with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    /// The body of an async function. Empty for a plug-in.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub script: String,
    /// A JS plug-in to run in place of a script (`core/harness.md`,
    /// "Sandbox"): no `execute`, so the child sends no `call` line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<Plugin>,
    /// A procedure to run in place of a script (`core/procedure.md`,
    /// "Script environment"): `now_ms` is the run's `started_at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub procedure: Option<ProcStart>,
    /// The seed of `Math.random` ([`seed`] of the step's idempotency key).
    pub seed: u64,
    /// What `Date.now()` gives: the `ts` of the step's first `step_started`.
    pub now_ms: i64,
    /// The runtime's memory limit in bytes (`tools.codemode.memory_max`).
    pub memory_max: u64,
    /// The time the script may run JavaScript, in ms
    /// (`tools.codemode.timeout`). Waits for answers do not count; agentd
    /// kills the child at the wall-clock timeout.
    pub timeout_ms: u64,
}

/// A plug-in's source, the body of a function of `input`, and its input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plugin {
    pub source: String,
    pub input: Value,
}

/// A procedure file (the ES module) and the run's `input`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcStart {
    pub source: String,
    pub input: Value,
}

/// The end of step `n`: `outcome` `ok` with the value, or `step_error` or
/// `bad_value` with the message as `value`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepDone {
    pub n: u32,
    pub outcome: String,
    pub value: Value,
}

/// One `execute`: `n` counts from 1 in the order the script calls it. A
/// procedure's call has its `kind`; `tool` is then the journal's name
/// (the label, the step's name or the tool).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    pub n: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<CallKind>,
    pub tool: String,
    pub args: Value,
}

/// The answer to call `n`: fleetd's [`gateway::Answer`] or the logged one.
/// [`CallOutcome::Ok`] resolves the promise with the value; any other
/// outcome rejects it with a `ToolError` of that code and the value as its
/// message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub n: u32,
    pub outcome: CallOutcome,
    pub value: Value,
}

impl Answer {
    #[must_use]
    pub fn new(n: u32, answer: gateway::Answer) -> Self {
        Self { n, outcome: answer.outcome, value: answer.value }
    }
}

/// One `console.log` (`out`) or `console.error` (`err`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Log {
    pub stream: Stream,
    pub line: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    Out,
    Err,
}

/// How the script ended: `{"return":…}` (a value other than `undefined`),
/// `{"error":…}` (the message), or `{}` (it returned `undefined`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Done {
    #[serde(
        rename = "return",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Done {
    #[must_use]
    pub fn error(text: impl Into<String>) -> Self {
        Self { value: None, error: Some(text.into()) }
    }
}

/// A `return` key holds a value, `null` included.
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

/// The seed of `Math.random` for the step with idempotency key `key`: the
/// first 8 bytes of its sha256.
#[must_use]
pub fn seed(key: &str) -> u64 {
    let hash = Hash::of(key.as_bytes());
    u64::from_str_radix(&hash.hex()[..16], 16).unwrap_or_default()
}

/// Writes `line` as one JSON line and flushes it.
///
/// # Errors
///
/// The writer's error, as text.
pub fn write_line<T: Serialize>(out: &mut dyn Write, line: &T) -> Result<(), String> {
    let mut text = serde_json::to_vec(line).map_err(|e| e.to_string())?;
    text.push(b'\n');
    out.write_all(&text).and_then(|()| out.flush()).map_err(|e| format!("cannot write: {e}"))
}

/// Reads one JSON line; `None` at the end of the input.
///
/// # Errors
///
/// The reader's error, or a line that is not a `T`.
pub fn read_line<T: for<'de> Deserialize<'de>>(
    input: &mut dyn BufRead,
) -> Result<Option<T>, String> {
    let mut text = String::new();
    match input.read_line(&mut text) {
        Ok(0) => Ok(None),
        Ok(_) => serde_json::from_str(&text).map(Some).map_err(|e| format!("bad line: {e}")),
        Err(e) => Err(format!("cannot read: {e}")),
    }
}
