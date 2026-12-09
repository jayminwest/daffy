//! JS plug-ins from agentd's side (`core/harness.md`, "Sandbox",
//! "Functions"): [`Sandbox`] is the core's `plugin::Runtime`, one child
//! `daffy-tool-exec <agentd> codemode` per run, as the tool user (H4);
//! [`check_definition`] compiles a definition's sources and runs nothing
//! (the core's `plugin::check`, which fleetd runs at a save too).
//!
//! The child is codemode's (`crate::codemode`): its start line carries a
//! `plugin` in place of a `script`, and it answers with console lines and
//! one `done` line. A plug-in has no `execute`, so a `call` line is a bad
//! line. agentd kills the child at the timeout, counted from the spawn.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use daffy_core::definition::Definition;
use daffy_core::plugin::{self, ErrorKind, Logs, PluginError, PluginRun, Ran};
use daffy_core::units::format_duration;
use serde_json::Value;

use crate::codemode::protocol::{Done, FromChild, Plugin, Start, Stream, ToChild};
use crate::codemode::{Child, Heard, Launch, RUNTIME};

/// Runs plug-ins, each in a child of its own.
#[derive(Debug, Clone)]
pub struct Sandbox {
    launch: Launch,
}

impl Sandbox {
    /// Plug-ins in the child that `launch` starts (`Env::codemode`).
    #[must_use]
    pub fn new(launch: Launch) -> Self {
        Self { launch }
    }

    fn drive(
        &self,
        source: &str,
        input: &Value,
        timeout: Duration,
        memory_max: u64,
        logs: &mut Logs,
    ) -> Result<Value, PluginError> {
        let deadline = Instant::now() + timeout;
        let runtime = |text: String| PluginError::new(ErrorKind::Runtime, text);
        let (tx, rx) = mpsc::channel();
        let mut child = Child::start(&self.launch, tx, |h| h)
            .map_err(|e| runtime(format!("cannot start the child: {e}")))?;
        child.send(&ToChild::Start(Start {
            script: String::new(),
            plugin: Some(Plugin { source: source.to_owned(), input: input.clone() }),
            procedure: None,
            seed: plugin::seed(input),
            now_ms: plugin::now_ms(input),
            memory_max,
            timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        }));
        let mut done = None;
        loop {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Heard::Line(FromChild::Log(l))) => logs.push(l.stream == Stream::Err, &l.line),
                Ok(Heard::Line(FromChild::Done(d))) => done = Some(d),
                Ok(Heard::Line(FromChild::Call(_) | FromChild::StepDone(_))) => {
                    child.kill();
                    return Err(runtime("a call line: a plug-in has no execute".into()));
                }
                Ok(Heard::End(None)) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(Heard::End(Some(e))) => {
                    child.kill();
                    return Err(runtime(e));
                }
                Err(RecvTimeoutError::Timeout) => {
                    child.kill();
                    let text = format!("timed out after {}", format_duration(timeout));
                    return Err(PluginError::new(ErrorKind::Timeout, text));
                }
            }
        }
        if let Some(done) = done {
            return ended(done);
        }
        let stderr = child.stderr();
        let told = if stderr.is_empty() { String::new() } else { format!(": {stderr}") };
        Err(runtime(format!("the child ended with no done line{told}")))
    }
}

impl plugin::Runtime for Sandbox {
    fn run(&self, source: &str, input: &Value, timeout: Duration, memory_max: u64) -> Ran {
        let started = Instant::now();
        let mut logs = Logs::default();
        let output = self.drive(source, input, timeout, memory_max, &mut logs);
        let run = PluginRun {
            source: plugin::source_hash(source),
            runtime: RUNTIME.into(),
            logs: logs.into_text(),
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        Ran { output, run }
    }
}

/// The output of a `done` line, or its error by kind. The texts are the
/// sandbox's (`codemode::sandbox`, `plugin.js`).
fn ended(done: Done) -> Result<Value, PluginError> {
    let error = match (done.value, done.error) {
        (_, Some(error)) => error,
        (Some(value), None) => return Ok(value),
        (None, None) => {
            let text =
                "the function returned nothing. Return the output, as { verdict: \"allow\" }";
            return Err(PluginError::new(ErrorKind::NoReturn, text));
        }
    };
    let kind = if error.starts_with("timed out after") {
        ErrorKind::Timeout
    } else if error.starts_with("script used more than") {
        ErrorKind::Memory
    } else if let Some(text) = error.strip_prefix("bad output: ") {
        return Err(PluginError::new(ErrorKind::BadOutput, text));
    } else if error.starts_with("the return value is not JSON") {
        ErrorKind::BadOutput
    } else {
        ErrorKind::Exception
    };
    Err(PluginError::new(kind, error))
}

/// The compile error of each plug-in of `def`, one line each:
/// `<field>: the JS does not compile: <error at line:col>.`
/// (`plugin::check_definition`).
#[must_use]
pub fn check_definition(def: &Definition) -> Vec<String> {
    plugin::check_definition(def).iter().map(ToString::to_string).collect()
}

#[cfg(test)]
mod tests;
