//! `bash`: `bash -c <command>` in `tools.workdir`, in its own process group.
//! stdout and stderr share one pipe, so the output keeps the order the
//! command wrote them. The last line is `exit <code>`, or `timed out after
//! <t>`. The spec puts this process IO in the core (`core/tools.md`).
//!
//! With `background: true` the effect is "start the job" (`core/step.md`,
//! "Backgrounded tools"): a unit through [`Jobs`], whose policy is always
//! `Verify`. agentd without units (macOS, M0-M2) refuses it.

use std::fmt::Write as _;
use std::io::Read as _;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    EffectPolicy, Output, StepCtx, Tool, ToolDef, ToolError, ToolUser, VerifyResult, parse,
};
use crate::background::{self, Jobs};
use crate::definition;
use crate::units::format_duration;

/// The `bash` tool. Policy: Surface; a background start: Verify.
#[derive(Debug, Clone)]
pub struct Bash {
    timeout: Duration,
    max_timeout: Duration,
    user: ToolUser,
    /// `None`: no background runs on this host.
    jobs: Option<Jobs>,
    limits: definition::Background,
}

#[derive(Deserialize)]
struct Input {
    command: String,
    timeout: Option<u64>,
    #[serde(default)]
    background: bool,
}

impl Bash {
    /// `bash` with `tools.bash.*`, run as `user`, and background jobs
    /// through `jobs` with `tools.background.*`.
    #[must_use]
    pub fn new(config: &definition::Tools, user: ToolUser, jobs: Option<Jobs>) -> Self {
        Self {
            timeout: config.bash.timeout,
            max_timeout: config.bash.max_timeout,
            user,
            jobs,
            limits: config.background.clone(),
        }
    }

    /// The effect "start the job" of a background call. The `timeout` does
    /// not apply: `tools.background.max_runtime` limits the job.
    fn start(&self, command: &str, ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        let Some(jobs) = &self.jobs else {
            return Err(ToolError(
                "background runs need systemd, and this agentd has none. Run the command \
                 without background."
                    .into(),
            ));
        };
        jobs.start(ctx.step_id, command, ctx.workdir, &self.limits).map_err(|e| {
            ToolError(format!(
                "cannot start background job {}: {e}",
                background::unit_name(ctx.step_id)
            ))
        })?;
        Ok(Output::text(background::started_text(ctx.step_id)))
    }
}

fn wants_background(input: &Value) -> bool {
    input.get("background") == Some(&Value::Bool(true))
}

impl Tool for Bash {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "bash".into(),
            description: "Run a command with bash -c in the working directory. Not a login \
                          shell; no state carries between calls. The output has stdout and \
                          stderr in the order the command wrote them, then `exit <code>`."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "The command to run."},
                    "timeout": {"type": "integer", "minimum": 1, "description": "Seconds. Default: the agent's tools.bash.timeout."},
                    "background": {"type": "boolean", "description": "Run it in the background."}
                },
                "required": ["command"],
                "additionalProperties": false
            }),
            policy: EffectPolicy::Surface,
            background: true,
        }
    }

    fn run(&self, input: &Value, ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        let input: Input = parse(input)?;
        if input.background {
            return self.start(&input.command, ctx);
        }
        let timeout = input.timeout.map_or(self.timeout, Duration::from_secs);
        if timeout > self.max_timeout {
            return Err(ToolError(format!(
                "timeout {} is over tools.bash.max_timeout ({}). Give a timeout of at most {} s.",
                format_duration(timeout),
                format_duration(self.max_timeout),
                self.max_timeout.as_secs()
            )));
        }
        let run = execute(&input.command, ctx, timeout, self.user)
            .map_err(|e| ToolError(format!("cannot run bash: {e}")))?;
        let mut text = run.output;
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        match run.end {
            End::TimedOut => {
                let _ = write!(text, "timed out after {}", format_duration(timeout));
                Err(ToolError(text))
            }
            End::Exited(code) => {
                let _ = write!(text, "exit {code}");
                if code == 0 { Ok(Output::text(text)) } else { Err(ToolError(text)) }
            }
        }
    }

    fn policy(&self, input: &Value) -> EffectPolicy {
        if wants_background(input) { EffectPolicy::Verify } else { EffectPolicy::Surface }
    }

    /// A background start happened when its unit runs or its exit-code
    /// file exists. Only a start step is `Verify`.
    fn verify(&self, input: &Value, ctx: &StepCtx<'_>) -> VerifyResult {
        let Some(jobs) = self.jobs.as_ref().filter(|_| wants_background(input)) else {
            return VerifyResult::CannotTell;
        };
        match jobs.started(ctx.step_id) {
            Ok(true) => VerifyResult::Happened(Output::text(background::started_text(ctx.step_id))),
            Ok(false) => VerifyResult::NotHappened,
            Err(_) => VerifyResult::CannotTell,
        }
    }
}

enum End {
    Exited(i32),
    TimedOut,
}

struct Run {
    output: String,
    end: End,
}

/// Runs `command` as `user` and waits at most `timeout`. Kills the process
/// group (as `user`: [`ToolUser::kill_group`]) when it times out, and also
/// when bash exits, so no child outlives the step.
fn execute(
    command: &str,
    ctx: &StepCtx<'_>,
    timeout: Duration,
    user: ToolUser,
) -> std::io::Result<Run> {
    let (mut reader, writer) = std::io::pipe()?;
    let mut cmd = user.command("bash");
    cmd.args(["--noprofile", "--norc", "-c", command])
        .current_dir(ctx.workdir)
        .env_remove("BASH_ENV")
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .process_group(0);
    let child = user.spawn(&mut cmd)?;
    // `cmd` holds the parent's copies of the writer ends: close them.
    drop(cmd);
    // The writer ends now live only in the child, so the pipe closes when
    // the last process in the group that holds it exits.
    let collect = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = reader.read_to_end(&mut bytes);
        bytes
    });
    let status = crate::process::wait_or_kill(child, timeout, |group| user.kill_group(group));
    let bytes = collect.join().unwrap_or_default();
    let output = String::from_utf8_lossy(&bytes).into_owned();
    let end = match status? {
        Some(status) => End::Exited(exit_code(status)),
        None => End::TimedOut,
    };
    Ok(Run { output, end })
}

/// The exit code as bash reports it: 128 + the signal for a killed process.
fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}
