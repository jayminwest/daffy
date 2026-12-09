//! The runner API's bodies (`fleetd/procedures.md`, "Runner API"): what
//! `agentd proc` on a run's VM and fleetd send each other. Both sides use
//! these types, so the wire has one definition.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::journal::{CallKind, Done, Outcome};
use crate::{Hash, Timestamp};

/// `GET /v1/proc/run`.
pub const RUN_PATH: &str = "/v1/proc/run";
/// `POST /v1/proc/heartbeat`.
pub const HEARTBEAT_PATH: &str = "/v1/proc/heartbeat";
/// `POST /v1/proc/calls/<n>`; its end is `.../<n>/done`.
pub const CALLS_PATH: &str = "/v1/proc/calls";
/// `POST /v1/proc/logs`.
pub const LOGS_PATH: &str = "/v1/proc/logs";
/// `POST /v1/proc/end`.
pub const END_PATH: &str = "/v1/proc/end";

/// The 409 codes that stop a runner at once: its pass is not the run's
/// current one, or the run ended.
pub const STOP_CODES: [&str; 2] = ["stale_pass", "run_ended"];

/// The answer to `GET /v1/proc/run`: what one pass runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunInfo {
    pub run: u64,
    pub pass: u32,
    pub epoch: u32,
    pub procedure: String,
    pub version: u64,
    /// The file, byte for byte.
    pub script: String,
    pub input: Value,
    /// The run's seed, hex.
    pub seed: String,
    /// The run clock until call 1 is answered.
    pub started_at: Timestamp,
    pub limits: RunLimits,
    pub heartbeat_ms: u64,
}

/// The limits a runner applies itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunLimits {
    /// Agent and execute calls in flight at once.
    pub parallel: u32,
    /// Script time in ms (`limits.timeout`).
    pub timeout_ms: u64,
}

/// `POST /v1/proc/heartbeat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heartbeat {
    pub runtime: String,
}

/// `POST /v1/proc/calls/<n>`: a call as the script makes it now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub kind: CallKind,
    pub name: String,
    pub args: Value,
    pub args_hash: Hash,
}

/// fleetd's answer to a [`Report`]: `procedure::decide` applied. A
/// `diverged` or `too_many` decision is a 409 that ends the run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decided {
    /// `run`, `run_again`, `resend` or `answer` (`Decision::code`).
    pub decision: String,
    /// `answer`: the journal's end of the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<Done>,
    /// An agent call's try: its log is `run-<id>/c<n>-<tries>`, or
    /// `run-<id>/e<epoch>-c<n>-<tries>` from epoch 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tries: Option<u32>,
    /// An agent call's definition text (`procedure::call_definition`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    /// An agent call's prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

impl Decided {
    /// `run` or `run_again`: the call has an effect now.
    #[must_use]
    pub fn runs(&self) -> bool {
        matches!(self.decision.as_str(), "run" | "run_again")
    }
}

/// `POST /v1/proc/calls/<n>/done`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallDone {
    #[serde(flatten)]
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
}

/// fleetd's answer to [`CallDone`]: the script's clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    pub ended_at: Timestamp,
}

/// One `console` line (`core/procedure.md`, "Logs").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    pub pass: u32,
    /// Calls answered when it was written.
    pub after: u32,
    /// `out` or `err`.
    pub stream: String,
    pub line: String,
}

/// `POST /v1/proc/logs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Logs {
    pub lines: Vec<LogLine>,
}

/// `POST /v1/proc/end`: the run ends, or the pass is lost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RunEnd {
    Ok { ok: bool, result: Value },
    Error { error: RunError },
    Lost { lost: String },
}

/// A run's `error_code` and `error`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunError {
    pub code: String,
    pub message: String,
}

/// The longest console line; a longer one is cut.
pub const MAX_LINE: usize = 4096;

/// `line` cut at [`MAX_LINE`] bytes, never inside a character.
#[must_use]
pub fn cut_line(line: &str) -> &str {
    let mut end = line.len().min(MAX_LINE);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    &line[..end]
}

/// The seed of the script's `Math.random`: the first 8 bytes of the sha256
/// of the run's seed bytes (hex in [`RunInfo::seed`]; text that is not hex
/// counts as its bytes).
#[must_use]
pub fn random_seed(seed_hex: &str) -> u64 {
    let bytes = hex(seed_hex).unwrap_or_else(|| seed_hex.as_bytes().to_vec());
    let hash = Hash::of(&bytes);
    u64::from_str_radix(&hash.hex()[..16], 16).unwrap_or_default()
}

fn hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_end_bodies_have_the_spec_form() {
        let ok = RunEnd::Ok { ok: true, result: json!(3) };
        assert_eq!(serde_json::to_value(&ok).unwrap(), json!({"ok": true, "result": 3}));
        let e =
            RunEnd::Error { error: RunError { code: "script_error".into(), message: "m".into() } };
        assert_eq!(
            serde_json::to_value(&e).unwrap(),
            json!({"error": {"code": "script_error", "message": "m"}})
        );
        let back: RunEnd = serde_json::from_value(json!({"lost": "the child crashed"})).unwrap();
        assert_eq!(back, RunEnd::Lost { lost: "the child crashed".into() });
    }

    #[test]
    fn a_call_end_flattens_its_outcome() {
        let d = CallDone {
            outcome: Outcome::Error { code: "step_error".into(), message: "boom".into() },
            result: None,
        };
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v, json!({"outcome": "error", "code": "step_error", "message": "boom"}));
        assert_eq!(serde_json::from_value::<CallDone>(v).unwrap(), d);
    }

    #[test]
    fn the_random_seed_is_of_the_seed_bytes() {
        assert_eq!(random_seed("00ff"), random_seed("00ff"));
        assert_ne!(random_seed("00ff"), random_seed("00fe"));
        assert_eq!(cut_line(&"é".repeat(3000)).len(), 4096);
    }
}
