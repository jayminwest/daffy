//! The output contract (docs/cli.md). Commands return data; this module alone
//! decides how it reaches the terminal:
//! - human mode: the result on stdout, `✗ message` and a hint on stderr
//! - `--json`: exactly one envelope document on stdout, errors included

use std::io::{self, Write};

use serde_json::{Map, Value, json};

use daffy_core::control::ErrorBody;

use crate::client::Remote;

/// Stable exit codes. Scripts and agents branch on these; never renumber.
pub mod exit {
    pub const OK: u8 = 0;
    pub const ERROR: u8 = 1;
    pub const USAGE: u8 = 2;
    pub const NOT_FOUND: u8 = 3;
    pub const CONFLICT: u8 = 4;
    pub const INVALID: u8 = 5;
    /// agentd is not running (`agentd/channels/cli.md`).
    pub const AGENTD_DOWN: u8 = 8;
    /// fleetd is not running (`fleetd/supervision.md`): the fleet VM's commands.
    pub const FLEETD_DOWN: u8 = 9;
    /// A wait ended with nothing done (`daffy proc` or a tools refresh timed out).
    pub const TIMEOUT: u8 = 10;
}

/// The exit code of a stable error code.
pub fn exit_of(code: &str) -> u8 {
    match code {
        "usage" => exit::USAGE,
        "not_found" | "unknown_room" | "unknown_message" => exit::NOT_FOUND,
        "conflict" => exit::CONFLICT,
        "invalid" => exit::INVALID,
        "agentd_down" => exit::AGENTD_DOWN,
        "fleetd_down" => exit::FLEETD_DOWN,
        "timeout" => exit::TIMEOUT,
        _ => exit::ERROR,
    }
}

/// Color only on a TTY; `NO_COLOR` wins, then `FORCE_COLOR`.
pub fn color_enabled(no_color: bool, force_color: Option<&str>, is_tty: bool) -> bool {
    if no_color {
        return false;
    }
    force_color.map_or(is_tty, |v| v != "0")
}

/// A command's result: `data` for `--json` (an object), `human` for the terminal.
pub struct Output {
    data: Value,
    human: String,
}

impl Output {
    pub fn new(data: Value, human: String) -> Self {
        Self { data, human }
    }
}

/// A failure as callers see it: a stable code, a message, a hint, an exit code.
#[derive(Debug, PartialEq)]
pub struct Failure {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
    pub exit: u8,
    /// Data fields of the failure's `--json` envelope ([`WithData`]).
    pub data: Option<Value>,
}

/// A remote failure whose `--json` envelope also carries `data`'s fields
/// (`daffy proc run --wait`: the run's `{run, status, result, error_code,
/// error}`). A data field named `error` replaces the message there.
#[derive(Debug)]
pub struct WithData(pub ErrorBody, pub Value);

impl std::fmt::Display for WithData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.error)
    }
}

impl std::error::Error for WithData {}

impl Failure {
    pub fn usage(message: &str, hint: String) -> Self {
        Self {
            code: "usage".into(),
            message: message.to_string(),
            hint: Some(hint),
            exit: exit::USAGE,
            data: None,
        }
    }

    fn remote(body: &ErrorBody, data: Option<Value>) -> Self {
        Self {
            code: stable(&body.code),
            message: body.error.clone(),
            hint: body.hint.clone(),
            exit: exit_of(&body.code),
            data,
        }
    }
}

impl From<&anyhow::Error> for Failure {
    fn from(err: &anyhow::Error) -> Self {
        if let Some(Remote(body)) = err.downcast_ref::<Remote>() {
            return Self::remote(body, None);
        }
        if let Some(WithData(body, data)) = err.downcast_ref::<WithData>() {
            return Self::remote(body, Some(data.clone()));
        }
        let Some(core) = err.downcast_ref::<daffy_core::Error>() else {
            return Self {
                code: "internal".into(),
                message: format!("{err:#}"),
                hint: None,
                exit: exit::ERROR,
                data: None,
            };
        };
        Self {
            code: core.code().into(),
            message: core.to_string(),
            hint: core.hint().map(str::to_string),
            exit: exit_of(core.code()),
            data: None,
        }
    }
}

/// agentd's code as given; an empty one is `internal`.
fn stable(code: &str) -> String {
    if code.is_empty() { "internal".into() } else { code.to_owned() }
}

#[expect(clippy::struct_excessive_bools, reason = "independent output switches")]
pub struct Ctx<'a> {
    pub out: &'a mut dyn Write,
    err: &'a mut dyn Write,
    pub command: &'static str,
    pub json: bool,
    pub quiet: bool,
    pub verbose: bool,
    pub color: bool,
    /// A streaming command: JSON documents are one line each.
    pub stream: bool,
}

impl<'a> Ctx<'a> {
    pub fn new(out: &'a mut dyn Write, err: &'a mut dyn Write, json: bool, color: bool) -> Self {
        Self {
            out,
            err,
            command: "",
            json,
            quiet: false,
            verbose: false,
            color: color && !json,
            stream: false,
        }
    }

    pub fn emit(&mut self, output: &Output) -> io::Result<u8> {
        if self.json {
            let mut doc = Map::new();
            doc.insert("success".into(), json!(true));
            doc.insert("command".into(), json!(self.command));
            if let Value::Object(fields) = &output.data {
                doc.extend(fields.clone());
            }
            self.write_json(&Value::Object(doc))?;
        } else if !output.human.is_empty() {
            writeln!(self.out, "{}", output.human)?;
        }
        Ok(exit::OK)
    }

    pub fn fail(&mut self, f: &Failure) -> io::Result<u8> {
        if self.json {
            let mut doc = json!({ "success": false, "command": self.command, "error": f.message, "code": f.code });
            if let (Some(hint), Value::Object(map)) = (&f.hint, &mut doc) {
                map.insert("hint".into(), json!(hint));
            }
            if let (Some(Value::Object(data)), Value::Object(map)) = (&f.data, &mut doc) {
                for (k, v) in data {
                    if !["success", "command", "code", "hint"].contains(&k.as_str()) {
                        map.insert(k.clone(), v.clone());
                    }
                }
            }
            self.write_json(&doc)?;
        } else {
            let mark = self.paint("31", "✗");
            writeln!(self.err, "{mark} {}", f.message)?;
            if let Some(hint) = &f.hint {
                let hint = self.paint("2", hint);
                writeln!(self.err, "  {hint}")?;
            }
        }
        Ok(f.exit)
    }

    /// Progress and confirmations; `--quiet` and `--json` silence them.
    pub fn info(&mut self, message: &str) -> io::Result<()> {
        if self.quiet || self.json { Ok(()) } else { writeln!(self.err, "{message}") }
    }

    /// A line the user must act on (an install link): stderr, also with
    /// `--quiet` and `--json`.
    pub fn notice(&mut self, message: &str) -> io::Result<()> {
        writeln!(self.err, "{message}")
    }

    /// A warning: stderr, also with `--quiet`; with `--json` it is in the
    /// envelope instead.
    pub fn warn(&mut self, message: &str) -> io::Result<()> {
        if self.json {
            return Ok(());
        }
        let mark = self.paint("33", "!");
        writeln!(self.err, "{mark} {message}")
    }

    /// Diagnostics shown only with `--verbose`.
    pub fn debug(&mut self, message: &str) -> io::Result<()> {
        if !self.verbose {
            return Ok(());
        }
        let message = self.paint("2", message);
        writeln!(self.err, "{message}")
    }

    fn paint(&self, sgr: &str, text: &str) -> String {
        if self.color { format!("\x1b[{sgr}m{text}\x1b[0m") } else { text.to_string() }
    }

    pub fn write_json(&mut self, doc: &Value) -> io::Result<()> {
        let text = if self.stream {
            serde_json::to_string(doc)
        } else {
            serde_json::to_string_pretty(doc)
        };
        let text = text.map_err(io::Error::other)?;
        writeln!(self.out, "{text}")
    }
}
