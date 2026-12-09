//! JS plug-ins (`core/harness.md`, "Plug-ins"): what a plug point and
//! agentd's sandbox share. The core does no process IO, so the sandbox is
//! a [`Runtime`] that agentd gives (`agentd::plugin`); this module holds
//! the data of one run and the rules that do not need the child.
//!
//! - [`Runtime::run`] runs one plug-in: the source, one JSON input, a
//!   timeout and a memory limit; it gives a [`Ran`], the output or a
//!   [`PluginError`], and always the [`PluginRun`] that the event stores.
//! - [`PluginRun`] goes in the event that commits the output
//!   (`hook_verdict.js`, the `Prefix`).
//! - [`seed`] and [`now_ms`]: what `Math.random` and `Date.now()` give,
//!   both functions of the input alone (invariant 2).
//! - [`check`] and [`check_definition`]: compile sources in the sandbox's
//!   engine, in the caller's process, and run nothing. agentd checks a
//!   definition at load; fleetd checks it before a save.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Hash;
use crate::codemode::args_hash;

pub(crate) mod check;

pub use check::{check, check_definition};

/// `PluginRun.logs` and a `PluginError`'s text are cut here.
pub const MAX_TEXT: usize = 4 * 1024;

/// One run of a plug-in, stored in the event that commits its output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRun {
    /// sha256 of the source text ([`source_hash`]).
    pub source: Hash,
    /// The sandbox's runtime string, e.g. `rquickjs-0.14.0/sandbox-2`.
    pub runtime: String,
    /// The console lines in order, `out: ` or `err: ` first, cut at
    /// [`MAX_TEXT`].
    pub logs: String,
    pub duration_ms: u64,
}

/// Why a run gave no output (`core/harness.md`, "Functions").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// It ran past its timeout, counted from the spawn.
    Timeout,
    /// It passed `plugins.memory_max`.
    Memory,
    /// It threw, or its source does not compile.
    Exception,
    /// It returned `undefined`.
    NoReturn,
    /// It returned a value that the plug point refuses, or a promise.
    BadOutput,
    /// The child crashed, could not start or wrote a bad line.
    Runtime,
}

impl ErrorKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Memory => "memory",
            Self::Exception => "exception",
            Self::NoReturn => "no_return",
            Self::BadOutput => "bad_output",
            Self::Runtime => "runtime",
        }
    }
}

/// A run that gave no output: its kind and its text, cut at [`MAX_TEXT`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginError {
    pub kind: ErrorKind,
    pub text: String,
}

impl PluginError {
    #[must_use]
    pub fn new(kind: ErrorKind, text: impl Into<String>) -> Self {
        Self { kind, text: cut(&text.into(), MAX_TEXT) }
    }
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.as_str(), self.text)
    }
}

impl std::error::Error for PluginError {}

/// What one run gave: the output or the error, and the run itself (also
/// for an error: every event of a plug-in has its run).
#[derive(Debug, Clone, PartialEq)]
pub struct Ran {
    pub output: Result<Value, PluginError>,
    pub run: PluginRun,
}

/// The sandbox that runs plug-ins: agentd's child (`agentd::plugin`), or a
/// fake in tests.
pub trait Runtime: Send + Sync {
    /// Runs `source` on `input`: starts the child, collects its console
    /// lines and its end, and kills it at `timeout` (`core/harness.md`,
    /// `plugin::run`). `memory_max` is in bytes.
    fn run(&self, source: &str, input: &Value, timeout: Duration, memory_max: u64) -> Ran;
}

/// `sha256:<hex>` of the source text, as UTF-8 bytes.
#[must_use]
pub fn source_hash(source: &str) -> Hash {
    Hash::of(source.as_bytes())
}

/// The seed of `Math.random`: the first 8 bytes of the sha256 of the
/// canonical JSON of `input` (codemode's [`args_hash`]).
#[must_use]
pub fn seed(input: &Value) -> u64 {
    u64::from_str_radix(&args_hash(input).hex()[..16], 16).unwrap_or_default()
}

/// What `Date.now()` gives: `input.now` in ms; 0 when it is not an
/// RFC 3339 time.
#[must_use]
pub fn now_ms(input: &Value) -> i64 {
    input
        .get("now")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<jiff::Timestamp>().ok())
        .map_or(0, jiff::Timestamp::as_millisecond)
}

/// The console lines of one run, `out: ` or `err: ` first, kept up to
/// [`MAX_TEXT`] bytes in all.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Logs(String);

impl Logs {
    /// Adds one line; `err` for `console.error`.
    pub fn push(&mut self, err: bool, line: &str) {
        if self.0.len() >= MAX_TEXT {
            return;
        }
        if !self.0.is_empty() {
            self.0.push('\n');
        }
        self.0.push_str(if err { "err: " } else { "out: " });
        self.0.push_str(line);
        self.0 = cut(&self.0, MAX_TEXT);
    }

    #[must_use]
    pub fn into_text(self) -> String {
        self.0
    }
}

/// `text` cut to at most `max` bytes, on a char boundary.
#[must_use]
pub fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_seed_depends_on_the_input_not_its_key_order() {
        let a = json!({"v": 1, "now": "2026-01-01T00:00:00Z"});
        let b: Value = serde_json::from_str(r#"{"now":"2026-01-01T00:00:00Z","v":1}"#).unwrap();
        assert_eq!(seed(&a), seed(&b));
        assert_ne!(seed(&a), seed(&json!({"v": 2})));
    }

    #[test]
    fn now_is_the_inputs_time_in_ms() {
        assert_eq!(now_ms(&json!({"now": "2026-01-01T00:00:01Z"})), 1_767_225_601_000);
        assert_eq!(now_ms(&json!({"now": "soon"})), 0);
        assert_eq!(now_ms(&json!({})), 0);
    }

    #[test]
    fn logs_name_their_stream_and_stop_at_4_kb() {
        let mut logs = Logs::default();
        logs.push(false, "one");
        logs.push(true, "two");
        assert_eq!(logs.clone().into_text(), "out: one\nerr: two");
        for _ in 0..100 {
            logs.push(false, &"é".repeat(40));
        }
        let text = logs.into_text();
        assert!(text.len() <= MAX_TEXT && text.len() > MAX_TEXT - 100, "{}", text.len());
    }

    #[test]
    fn an_error_shows_its_kind_and_a_cut_text() {
        let e = PluginError::new(ErrorKind::NoReturn, "x".repeat(10_000));
        assert_eq!(e.text.len(), MAX_TEXT);
        assert!(e.to_string().starts_with("no_return: xxx"));
    }
}
