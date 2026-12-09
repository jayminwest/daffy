//! One hook process (`core/hooks.md`, "Protocol"): no shell, a minimal
//! environment, one JSON object on stdin, one on stdout. stdin, stdout and
//! stderr are served at the same time, so a hook that writes first does not
//! block. A timeout kills the hook's process group.

use std::io::{Read, Write as _};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::process::{Command, Stdio};
use std::thread::JoinHandle;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{HookPoint, Hooks, StepInfo, Subject, Verdict};
use crate::definition::Hook;
use crate::log::utc;
use crate::units::format_duration;

/// stdout over this is bad JSON.
const MAX_STDOUT: usize = 1024 * 1024;
/// stderr in `error` is cut here.
const MAX_STDERR: usize = 4 * 1024;

/// A hook's answer, checked against its point.
#[derive(Debug)]
pub(super) struct Reply {
    pub verdict: Verdict,
    pub reason: String,
    /// The new output or body, for `replace` only.
    pub output: Option<String>,
}

#[derive(Deserialize)]
struct Wire {
    verdict: Verdict,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    output: Option<String>,
}

/// The notify hooks that [`Hooks::run_notify`] started. Dropping it does
/// not stop them; [`Notified::join`] waits, for tests and shutdown.
#[derive(Debug)]
#[must_use = "drop it to not wait, or join it"]
pub struct Notified(Vec<JoinHandle<()>>);

impl Notified {
    /// Waits for every hook to end (each one ends by its timeout at most).
    pub fn join(self) {
        for h in self.0 {
            let _ = h.join();
        }
    }
}

impl Hooks {
    /// Starts the matching hooks of the notify `point` and does not wait
    /// (invariant 6). A failure is one line on the stderr sink, not an event.
    pub fn run_notify(&self, point: HookPoint, subject: &Subject) -> Notified {
        let handles = self
            .matching(point, subject)
            .map(|hook| {
                let stdin = self.input(point, subject).to_string().into_bytes();
                let (this, hook) = (self.clone(), hook.clone());
                std::thread::spawn(move || {
                    if let Err(e) = this.call(point, &hook, &stdin) {
                        (this.stderr)(&format!(
                            "hook {} {} failed: {e}",
                            point.as_str(),
                            hook.name
                        ));
                    }
                })
            })
            .collect();
        Notified(handles)
    }

    /// The hook's input object (`core/hooks.md`, "Input"): a `cmd` hook's
    /// stdin, a JS hook's `input`.
    pub(super) fn input(&self, point: HookPoint, subject: &Subject) -> Value {
        let (mut step_id, mut attempt, mut step, mut output) = (None, None, None, None);
        let (mut item, mut continues) = (Value::Null, None);
        match subject {
            Subject::Step { step_id: id, attempt: a, step: s, output: o } => {
                (step_id, attempt, step, output) =
                    (Some(id.get()), Some(*a), Some(s), o.as_deref());
            }
            Subject::Item { item: i, body, wake, .. } => {
                let mut i = match i {
                    Value::Object(m) => m.clone(),
                    other => serde_json::Map::from_iter([("item".to_owned(), other.clone())]),
                };
                i.insert("body".into(), json!(body));
                i.insert("verdict".into(), json!(wake));
                item = Value::Object(i);
            }
            Subject::Idle { continues: c } => continues = Some(*c),
            Subject::None => {}
        }
        json!({
            "v": 1,
            "point": point,
            "agent": self.agent,
            "now": utc(self.clock.now()),
            "step_id": step_id,
            "attempt": attempt,
            "step": step,
            "output": output,
            "item": item,
            "continues": continues,
        })
    }

    /// Runs `hook` with `stdin` and gives its stdout, or the error text.
    pub(super) fn call(
        &self,
        point: HookPoint,
        hook: &Hook,
        stdin: &[u8],
    ) -> Result<Vec<u8>, String> {
        let Some((exe, args)) = hook.cmd.split_first() else {
            return Err("cmd is empty".into());
        };
        let mut child = Command::new(exe)
            .args(args)
            .env_clear()
            .env("DAFFY_AGENT", &self.agent)
            .env("DAFFY_HOOK_POINT", point.as_str())
            .env("DAFFY_HOOK_NAME", &hook.name)
            .env("PATH", &self.config.path)
            .env("HOME", &self.home)
            .current_dir(&self.workdir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|e| format!("cannot start {exe}: {e}"))?;
        let mut pipe_in = child.stdin.take();
        let input = stdin.to_vec();
        let feed = std::thread::spawn(move || {
            if let Some(p) = pipe_in.as_mut() {
                // A hook may exit without reading stdin: a broken pipe is fine.
                let _ = p.write_all(&input);
            }
        });
        let out = child.stdout.take().map(|p| std::thread::spawn(move || drain(p, MAX_STDOUT)));
        let err = child.stderr.take().map(|p| std::thread::spawn(move || drain(p, MAX_STDERR)));
        let status = crate::process::wait_or_kill(child, hook.timeout, crate::process::kill_group);
        let _ = feed.join();
        let (stdout, over) = out.and_then(|h| h.join().ok()).unwrap_or_default();
        let (stderr, _) = err.and_then(|h| h.join().ok()).unwrap_or_default();
        let stderr = String::from_utf8_lossy(&stderr);
        let with_stderr = |what: String| {
            let stderr = stderr.trim_end();
            if stderr.is_empty() { what } else { format!("{what}; stderr: {stderr}") }
        };
        match status.map_err(|e| format!("cannot wait for {exe}: {e}"))? {
            None => Err(with_stderr(format!("timed out after {}", format_duration(hook.timeout)))),
            Some(s) if !s.success() => {
                let code = s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0));
                Err(with_stderr(format!("exit {code}")))
            }
            Some(_) if over => Err(with_stderr("bad JSON: stdout is over 1 MB".into())),
            Some(_) => Ok(stdout),
        }
    }
}

/// Parses a gate hook's stdout. A verdict that `point` does not allow is
/// bad JSON (`core/hooks.md`, "Failures"); so is `replace` at a model step.
pub(super) fn parse(point: HookPoint, subject: &Subject, stdout: &[u8]) -> Result<Reply, String> {
    let wire: Wire = serde_json::from_slice(stdout).map_err(|e| format!("bad JSON: {e}"))?;
    let name = serde_json::to_value(wire.verdict)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let model = matches!(subject, Subject::Step { step: StepInfo::Model { .. }, .. });
    let valid: Vec<&str> =
        point.verdicts().iter().copied().filter(|v| !(model && *v == "replace")).collect();
    if !valid.contains(&name.as_str()) {
        return Err(format!(
            "bad JSON: verdict {name} is not allowed at {}. Valid: {}",
            point.as_str(),
            valid.join(", ")
        ));
    }
    if wire.verdict == Verdict::Replace && wire.output.is_none() {
        return Err("bad JSON: verdict replace needs output, the new text".into());
    }
    let output = if wire.verdict == Verdict::Replace { wire.output } else { None };
    Ok(Reply { verdict: wire.verdict, reason: wire.reason, output })
}

/// Reads `r` to its end and keeps the first `limit` bytes. `true`: more came.
fn drain(mut r: impl Read, limit: usize) -> (Vec<u8>, bool) {
    let (mut keep, mut over, mut buf) = (Vec::new(), false, [0u8; 8192]);
    loop {
        match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let room = limit.saturating_sub(keep.len());
                over |= n > room;
                keep.extend_from_slice(buf.get(..n.min(room)).unwrap_or_default());
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    (keep, over)
}
