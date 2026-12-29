//! exe.dev's HTTPS API through the `daffy-exe-api` integration
//! (`fleetd/supervision.md`, "exe.dev access"; `agentd/vm.md`,
//! "Integrations"). fleetd posts a command line to `/exec`; the
//! integration adds the bearer token, so the token never reaches the fleet
//! VM. `/exec` has no stdin: every argument is in the command line.
//!
//! fleetd sends `Accept: application/x-ndjson`, so exe.dev answers one JSON
//! object per line: `{"stdout": b64}`, `{"stderr": b64}`, then
//! `{"exit_code": n}`, or `{"error": ".."}` if the VM never reports one.
//!
//! The token's `cmds` allow `ls`, `ssh` and `integrations add` (P9, P11).

use std::fmt;
use std::time::Duration;

use base64::Engine as _;
use serde_json::Value;

/// exe.dev answers `/exec` within 30 s.
const TIMEOUT: Duration = Duration::from_secs(35);

/// The agent VM's NixOS binaries. exe.dev's exec shell (`/exe.dev/bin/sh`)
/// has no NixOS `PATH`, so `ssh <vm> systemctl` exits 127 (checked live
/// 2026-10-27): a command on a VM names its binary by absolute path.
pub const SW: &str = "/run/current-system/sw/bin";

/// sudo on an agent VM: the setuid wrappers are in `/run/wrappers/bin`, not
/// in [`SW`].
pub const SUDO: &str = "/run/wrappers/bin/sudo";

/// How many bytes of stderr an [`ExecError::Exit`] keeps.
const STDERR_MAX: usize = 500;

/// Why [`ExeApi::exec`] has no output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecError {
    /// `daffy-exe-api` or exe.dev did not run the command, or did not say
    /// how it ended.
    Api(String),
    /// The command ran and exited non-zero.
    Exit { code: i64, stderr: String },
}

impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api(text) => f.write_str(text),
            Self::Exit { code, stderr } if stderr.is_empty() => {
                write!(f, "the command exited {code}")
            }
            Self::Exit { code, stderr } => write!(f, "the command exited {code}: {stderr}"),
        }
    }
}

/// A client of `/exec`. Cheap to clone.
#[derive(Debug, Clone)]
pub struct ExeApi {
    http: reqwest::Client,
    url: String,
    /// The integration's name, for errors.
    name: &'static str,
}

impl ExeApi {
    /// A client of the integration at `url` (`https://daffy-exe-api.int.exe.xyz`).
    #[must_use]
    pub fn new(url: &str) -> Self {
        Self::named(url, "daffy-exe-api")
    }

    /// A client of another integration to exe.dev's `/exec`, such as
    /// `daffy-exe-proc` (`fleetd/procedures.md`, "Run VMs"), named `name`
    /// in errors.
    #[must_use]
    pub fn named(url: &str, name: &'static str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self { http, url: url.trim_end_matches('/').to_owned(), name }
    }

    /// Runs `command` (for example `ls --json`) and returns its stdout.
    ///
    /// # Errors
    ///
    /// [`ExecError::Exit`] if the command exited non-zero, else
    /// [`ExecError::Api`]. The text never holds the command, which may hold
    /// a secret.
    pub async fn exec(&self, command: &str) -> Result<String, ExecError> {
        self.run(command).await?.ok()
    }

    /// Runs `command` and returns how it ended, also with a non-zero exit:
    /// for a command whose stdout says why (`daffy files --json`).
    ///
    /// # Errors
    ///
    /// [`ExecError::Api`] only, as [`ExeApi::exec`].
    pub async fn run(&self, command: &str) -> Result<Exited, ExecError> {
        let unreachable = |e: reqwest::Error| {
            ExecError::Api(format!("cannot reach {}: {}", self.name, e.without_url()))
        };
        let res = self
            .http
            .post(format!("{}/exec", self.url))
            .header("content-type", "text/plain")
            .header("accept", "application/x-ndjson")
            .body(command.to_owned())
            .send()
            .await
            .map_err(unreachable)?;
        let status = res.status();
        let ndjson = res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("application/x-ndjson"));
        let body = res.text().await.map_err(unreachable)?;
        if !status.is_success() {
            return Err(ExecError::Api(format!(
                "exe.dev answered {}: {}",
                status.as_u16(),
                body.trim()
            )));
        }
        if ndjson {
            ended(&body)
        } else {
            Ok(Exited { code: 0, stdout: body, stderr: String::new() })
        }
    }
}

/// How a command on the VM ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exited {
    pub code: i64,
    pub stdout: String,
    /// Its last [`STDERR_MAX`] bytes, trimmed.
    pub stderr: String,
}

impl Exited {
    /// The stdout of exit 0, else [`ExecError::Exit`].
    ///
    /// # Errors
    ///
    /// [`ExecError::Exit`] for a non-zero exit code.
    pub fn ok(self) -> Result<String, ExecError> {
        if self.code == 0 {
            Ok(self.stdout)
        } else {
            Err(ExecError::Exit { code: self.code, stderr: self.stderr })
        }
    }
}

/// How the command of an ndjson answer ended.
fn ended(body: &str) -> Result<Exited, ExecError> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    for line in body.lines().filter(|l| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(line)
            .map_err(|e| ExecError::Api(format!("exe.dev sent a line that is not JSON: {e}")))?;
        let text = |key| v.get(key).and_then(Value::as_str);
        if let Some(s) = text("stdout") {
            out.extend(b64.decode(s).map_err(|e| bad("stdout", &e))?);
        } else if let Some(s) = text("stderr") {
            err.extend(b64.decode(s).map_err(|e| bad("stderr", &e))?);
        } else if let Some(code) = v.get("exit_code").and_then(Value::as_i64) {
            let stdout = String::from_utf8_lossy(&out).into_owned();
            return Ok(Exited { code, stdout, stderr: clip(&err) });
        } else if let Some(e) = text("error") {
            return Err(ExecError::Api(format!("exe.dev: {e}")));
        }
    }
    Err(ExecError::Api("exe.dev's answer was cut off before the exit code".into()))
}

fn bad(stream: &str, e: &base64::DecodeError) -> ExecError {
    ExecError::Api(format!("exe.dev sent {stream} that is not base64: {e}"))
}

/// The last [`STDERR_MAX`] bytes of `err`, trimmed.
fn clip(err: &[u8]) -> String {
    let text = String::from_utf8_lossy(err);
    let text = text.trim();
    let mut at = text.len().saturating_sub(STDERR_MAX);
    while !text.is_char_boundary(at) {
        at += 1;
    }
    text[at..].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(body: &str) -> Result<String, ExecError> {
        ended(body)?.ok()
    }

    fn line(key: &str, text: &str) -> String {
        let b = base64::engine::general_purpose::STANDARD.encode(text);
        format!("{{\"{key}\":\"{b}\"}}\n")
    }

    #[test]
    fn exit_0_is_the_stdout_of_every_line() {
        let body = format!(
            "{}{}{}{{\"exit_code\":0}}\n",
            line("stdout", "a\n"),
            line("stderr", "w"),
            line("stdout", "b\n")
        );
        assert_eq!(lines(&body), Ok("a\nb\n".into()));
    }

    #[test]
    fn exit_127_is_an_exit_with_stderr() {
        let body =
            format!("{}{{\"exit_code\":127}}\n", line("stderr", "sh: systemctl: not found\n"));
        assert_eq!(
            lines(&body),
            Err(ExecError::Exit { code: 127, stderr: "sh: systemctl: not found".into() })
        );
    }

    #[test]
    fn an_error_line_or_no_exit_code_is_an_api_error() {
        assert!(
            matches!(lines("{\"error\":\"vm gone\"}\n"), Err(ExecError::Api(e)) if e.contains("vm gone"))
        );
        assert!(
            matches!(lines(&line("stdout", "half")), Err(ExecError::Api(e)) if e.contains("cut off"))
        );
        assert!(matches!(lines("<html>"), Err(ExecError::Api(_))));
    }

    #[test]
    fn a_run_keeps_the_stdout_of_a_non_zero_exit() {
        let body = format!("{}{{\"exit_code\":3}}\n", line("stdout", "{\"code\":\"not_found\"}"));
        let ended = ended(&body).unwrap();
        assert_eq!((ended.code, ended.stdout.as_str()), (3, "{\"code\":\"not_found\"}"));
        assert!(matches!(ended.ok(), Err(ExecError::Exit { code: 3, .. })));
    }

    #[test]
    fn stderr_keeps_its_tail() {
        let long = format!("{}é{}", "x".repeat(600), "end");
        let s = clip(long.as_bytes());
        assert!(s.ends_with("end") && s.len() <= STDERR_MAX);
    }
}
