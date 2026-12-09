//! [`Systemd`]: the core's [`Units`] over `systemd-run` and `systemctl`
//! (`core/step.md`, "Backgrounded tools"; `agentd/vm.md`). Linux only.
//!
//! A job is a transient service `daffy-bg-<step_id>`. systemd opens its
//! two files before it drops to the tool user: stdout is `output`, stderr
//! is `exit_code`. The wrapper sends the command's stdout and stderr to
//! stdout, in the order it wrote them, then writes the exit code and a
//! newline to stderr. So the tool user needs no access to `<data>`. With a
//! tool user systemd opens them as root, so they live in
//! [`JOB_OUTPUT`](crate::JOB_OUTPUT), which only root can write: a path
//! through `<data>` would let `daffy` swap in a symlink.
//!
//! Without a tool user the job runs in agentd's own user manager
//! (`--user`). With one, agentd cannot make a transient unit: polkit cannot
//! see its `User=`. agentd writes the job file `<data>/bg/<step_id>/job`
//! (the command, the workdir, the limits, the environment) and starts
//! `daffy-bg-start@<step_id>.service`. That fixed unit runs
//! [`launch`] (`agentd bg-start`) as root, and its arguments, not the job
//! file, give the user, the unit name and the paths. A thaw is the same:
//! systemd checks a thaw as a `start` of the job unit, which daffy may not
//! do, so agentd starts the fixed `daffy-bg-thaw@<step_id>.service`. Once
//! a job's item is in the log, `daffy-bg-clean@<step_id>.service` removes
//! its root-owned output directory.
//!
//! A job unit of the tool user is not `--collect`ed: when it fails, systemd
//! keeps its `Result=` until `daffy-bg-clean@` resets it, so a job killed
//! with no exit code (by `MemoryMax`) still says how ([`Units::outcome`]).
//! In agentd's own manager no clean step runs, so a job there is collected
//! at once.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use daffy_core::Seq;
use daffy_core::background::{
    JOB_FILE, Jobs, MainEnd, Outcome, SubUnit, Unit, UnitState, Units, unit_name,
};
use daffy_core::children::SUB_UNIT;
use daffy_core::definition;
use daffy_core::tools::{ToolUser, tool_env};
use serde::{Deserialize, Serialize};

/// The wrapper, run as `bash -c WRAPPER daffy-bg <command>`. Only the exit
/// code reaches its stderr (bash's own notes, such as `Terminated`, go to
/// `/dev/null`). It ignores the SIGTERM of `RuntimeMaxSec` (the command,
/// which gets it too, does not), so it still writes the exit code, 143.
pub(crate) const WRAPPER: &str = "exec 3>&2 2>/dev/null\n\
                                  trap : TERM\n\
                                  bash --noprofile --norc -c \"$1\" 2>&1 3>&- </dev/null\n\
                                  printf '%d\\n' \"$?\" >&3\n";

mod beneath;
mod sub;

pub(crate) use sub::SubStart;

/// `systemd-run` and `systemctl`.
#[derive(Debug, Default, Clone, Copy)]
pub struct Systemd;

/// `--user` for a job that runs as agentd.
fn manager(user: ToolUser) -> Option<&'static str> {
    match user {
        ToolUser::Agentd => Some("--user"),
        ToolUser::Uid { .. } => None,
    }
}

/// The `systemd-run` arguments that start `unit`, with its environment
/// (a foreground `bash`'s) as `--setenv`.
pub(crate) fn start_args(unit: &Unit) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    let mut push = |s: String| args.push(s.into());
    if let Some(m) = manager(unit.user) {
        push(m.into());
    }
    push("--quiet".into());
    if unit.user == ToolUser::Agentd {
        // No clean step resets a failed unit in agentd's own manager.
        push("--collect".into());
    }
    push(format!("--unit={}", unit.name));
    if let ToolUser::Uid { uid, gid, .. } = unit.user {
        push(format!("--uid={uid}"));
        push(format!("--gid={gid}"));
    }
    push(format!("--working-directory={}", unit.workdir.display()));
    let l = &unit.limits;
    for property in [
        format!("RuntimeMaxSec={}", l.max_runtime.as_secs()),
        format!("MemoryMax={}", l.memory_max.bytes()),
        format!("CPUQuota={}%", l.cpu_quota.get()),
        // No setuid program or file capability the job runs gains a privilege.
        "NoNewPrivileges=yes".into(),
        "StandardInput=null".into(),
        format!("StandardOutput=truncate:{}", unit.output.display()),
        format!("StandardError=truncate:{}", unit.exit_code.display()),
    ] {
        push(format!("--property={property}"));
    }
    args.extend(unit.env.iter().filter_map(|(name, value)| setenv(name, value)));
    for a in ["--", "bash", "--noprofile", "--norc", "-c", WRAPPER, "daffy-bg"] {
        args.push(a.into());
    }
    args.push(unit.command.clone().into());
    args
}

/// `--setenv=NAME=VALUE`, or `None` for a variable that systemd cannot
/// hold: a name that is not a shell name, or a value that is not UTF-8 or
/// has a control character other than a tab or a newline.
pub(crate) fn setenv(name: &OsStr, value: &OsStr) -> Option<OsString> {
    let (name, value) = (name.to_str()?, value.to_str()?);
    let mut chars = name.chars();
    let shell_name = chars.next().is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric());
    let clean = !value.chars().any(|c| c.is_control() && c != '\t' && c != '\n');
    (shell_name && clean).then(|| format!("--setenv={name}={value}").into())
}

/// The [`Outcome`] in the `NAME=value` lines of `systemctl show`: only for
/// a unit whose `ActiveState` is `failed`. `ExecMainCode` is 1 (exited),
/// 2 (killed) or 3 (dumped core); 0 when the main process never ran.
pub(crate) fn parse_outcome(text: &str) -> Option<Outcome> {
    let get = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('='));
    if get("ActiveState")? != "failed" {
        return None;
    }
    let status = get("ExecMainStatus").and_then(|s| s.parse().ok());
    let main = match (get("ExecMainCode"), status) {
        (Some("1"), Some(n)) => Some(MainEnd::Exited(n)),
        (Some("2" | "3"), Some(n)) => Some(MainEnd::Signal(n)),
        _ => None,
    };
    Some(Outcome { result: get("Result")?.to_owned(), main })
}

/// The fixed unit that starts the job of `step` as root.
fn starter(step: &str) -> String {
    format!("daffy-bg-start@{step}.service")
}

/// The fixed unit that thaws the job or subsession unit `name` as root:
/// `daffy-bg-thaw@<step_id>` or `daffy-sub-thaw@<instance>`.
fn thawer(name: &str) -> io::Result<String> {
    if let Some(instance) = name.strip_prefix(SUB_UNIT) {
        return Ok(format!("daffy-sub-thaw@{instance}.service"));
    }
    Ok(format!("daffy-bg-thaw@{}.service", step_of(name)?))
}

/// The fixed unit that removes the output directory of the job of `step`
/// as root.
fn cleaner(step: &str) -> String {
    format!("daffy-bg-clean@{step}.service")
}

/// The `<step_id>` of a job unit `daffy-bg-<step_id>`.
fn step_of(name: &str) -> io::Result<&str> {
    name.strip_prefix("daffy-bg-").ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, format!("{name}: not a job unit"))
    })
}

/// The job file: what agentd chooses for a job. Nothing in it names a
/// user, a unit or a path that systemd opens. The environment reaches
/// only the job, which runs as the tool user.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    command: String,
    workdir: PathBuf,
    limits: definition::Background,
    /// In the format of `tools::tool_env::VAR`.
    #[serde(default)]
    env: String,
}

/// Writes the job file of `unit`.
fn write_spec(unit: &Unit) -> io::Result<()> {
    let spec = Spec {
        command: unit.command.clone(),
        workdir: unit.workdir.clone(),
        limits: unit.limits.clone(),
        env: tool_env::encode(&unit.env),
    };
    std::fs::write(&unit.job, serde_json::to_vec(&spec)?)
}

/// `agentd bg-start --data <data> --tool-user <user> <step>`, as root in
/// `daffy-bg-start@<step>.service` (`agentd/vm.md`): starts the job of
/// `step` from its job file, as `user`, with its output in
/// `<JOB_OUTPUT>/<step>/`.
///
/// # Errors
///
/// No tool user, a step that is not a number, a missing or bad job file
/// (a symlink on its way below `data`, not a regular file, or too large),
/// an output directory that is not root's alone, or
/// `systemd-run` fails.
pub(crate) fn launch(data: &Path, user: ToolUser, step: &str) -> io::Result<()> {
    let output = Path::new(crate::JOB_OUTPUT);
    let args = launch_args(data, output, user, step)?;
    make_output_dir(output, step)?;
    run("systemd-run", &args).map(drop)
}

/// Makes `<output>/<step>/` for the unit's files. `output` must be a
/// directory, not a symlink, that root owns and only root can write: each
/// path that systemd opens as root then runs through no directory that
/// another user can change.
fn make_output_dir(output: &Path, step: &str) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
    let meta = std::fs::symlink_metadata(output)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", output.display())))?;
    if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is not a directory that only root can write; refusing to open job files there",
                output.display()
            ),
        ));
    }
    std::fs::DirBuilder::new().recursive(true).mode(0o755).create(output.join(step))
}

/// The `systemd-run` arguments of [`launch`]. The unit name, the user and
/// the two output paths (under `output`) come from the arguments, so a job
/// file cannot choose them.
pub(crate) fn launch_args(
    data: &Path,
    output: &Path,
    user: ToolUser,
    step: &str,
) -> io::Result<Vec<OsString>> {
    let invalid = |what: String| io::Error::new(io::ErrorKind::InvalidInput, what);
    if user == ToolUser::Agentd {
        return Err(invalid("bg-start needs --tool-user".into()));
    }
    let id = Seq(step.parse().map_err(|_| invalid(format!("step {step:?} is not a number")))?);
    let jobs = Jobs::new(Arc::new(Systemd), data, Some(output), user);
    let file = jobs.dir(id).join(JOB_FILE);
    let bytes = beneath::read_beneath(data, &file)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", file.display())))?;
    let bad =
        |e: String| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", file.display()));
    let spec: Spec = serde_json::from_slice(&bytes).map_err(|e| bad(e.to_string()))?;
    let env = tool_env::decode(OsStr::new(&spec.env)).map_err(bad)?.into_iter().collect();
    let unit = Unit {
        name: unit_name(id),
        command: spec.command,
        workdir: spec.workdir,
        env,
        user,
        job: file,
        output: jobs.output_path(id),
        exit_code: jobs.exit_code_path(id),
        limits: spec.limits,
    };
    Ok(start_args(&unit))
}

/// Runs `program` with `args`; its stdout, or an error with its stderr.
pub(crate) fn run(program: &str, args: &[OsString]) -> io::Result<String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| io::Error::new(e.kind(), format!("{program}: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(io::Error::other(format!("{program}: {}: {}", out.status, err.trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The `busctl` arguments that freeze or thaw `name` through the manager's
/// `FreezeUnit` or `ThawUnit` (agentd's own PATH has systemd). Not
/// `systemctl freeze`: it first calls `RefUnit`, which polkit checks as the
/// verb `ref`, which daffy may not do; and with `--no-block` systemd v262's
/// `systemctl` aborts on an assertion after the freeze. The reply comes
/// only once the unit is frozen (`bus_unit_method_freezer_generic`). The
/// manager takes only a full unit name: it adds no `.service`, as
/// `systemctl` and `systemd-run --unit` do, and answers "Unit daffy-bg-N
/// not loaded" to a bare one.
pub(crate) fn hold_args(user: ToolUser, frozen: bool, name: &str) -> Vec<OsString> {
    let method = if frozen { "FreezeUnit" } else { "ThawUnit" };
    let unit = service(name);
    manager(user)
        .into_iter()
        .chain([
            "--allow-interactive-authorization=no",
            "call",
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
            method,
            "s",
            &unit,
        ])
        .map(Into::into)
        .collect()
}

/// The full unit name of the job unit `name`: `name.service`.
fn service(name: &str) -> String {
    if name.ends_with(".service") { name.to_owned() } else { format!("{name}.service") }
}

/// Whether `FreezerState` (one of `running`, `freezing`, `frozen`,
/// `thawing`, or one of those `-by-parent`) is the hold `frozen` asks for.
fn is_held(state: &str, frozen: bool) -> bool {
    state.trim() == if frozen { "frozen" } else { "running" }
}

/// `systemctl` in the manager of `user`. It never waits for a password:
/// polkit answers from its rules alone.
fn systemctl(user: ToolUser, args: &[&str]) -> io::Result<String> {
    let all: Vec<OsString> = manager(user)
        .into_iter()
        .chain(["--no-ask-password"])
        .chain(args.iter().copied())
        .map(Into::into)
        .collect();
    run("systemctl", &all)
}

impl Units for Systemd {
    fn start(&self, unit: &Unit) -> io::Result<()> {
        if unit.user == ToolUser::Agentd {
            return run("systemd-run", &start_args(unit)).map(drop);
        }
        let step = step_of(&unit.name)?;
        write_spec(unit)?;
        run("systemctl", &["start".into(), starter(step).into()]).map(drop)
    }

    /// Without a tool user agentd makes the unit in its own user manager.
    /// With one, the root helper `daffy-sub-start@<instance>` makes it
    /// (`agentd sub-start`).
    fn start_subsession(&self, unit: &SubUnit) -> io::Result<()> {
        if unit.user == ToolUser::Agentd {
            let exe = std::env::current_exe()?;
            return run("systemd-run", &sub::start_args(unit, &exe)?).map(drop);
        }
        run("systemctl", &["--no-ask-password".into(), "start".into(), sub::starter(&unit.name)?])
            .map(drop)
    }

    /// `daffy-child@<name>` is a fixed unit (`agentd/vm.md`): the polkit
    /// rule lets `daffy` start it.
    fn start_subagent(&self, name: &str, user: ToolUser) -> io::Result<()> {
        systemctl(user, &["start", &daffy_core::children::subagent::unit(name)]).map(drop)
    }

    fn state(&self, name: &str, user: ToolUser) -> io::Result<UnitState> {
        let state = systemctl(user, &["show", "--property=ActiveState", "--value", name])?;
        Ok(match state.trim() {
            "active" | "activating" | "deactivating" | "reloading" | "refreshing" => {
                UnitState::Running
            }
            _ => UnitState::Gone,
        })
    }

    /// `systemctl show` needs no polkit rule: anyone may read a unit.
    fn outcome(&self, name: &str, user: ToolUser) -> io::Result<Option<Outcome>> {
        let properties = "--property=ActiveState,Result,ExecMainCode,ExecMainStatus";
        Ok(parse_outcome(&systemctl(user, &["show", properties, name])?))
    }

    /// polkit sees a freeze as a `stop` of `name`, which daffy may do, and
    /// a thaw as a `start`, which it may not: with a tool user, the root
    /// helper thaws. A unit already in the hold is left alone, and a call
    /// that fails is a success if the unit is in the hold after it.
    fn hold(&self, name: &str, user: ToolUser, frozen: bool) -> io::Result<()> {
        let held = || -> io::Result<bool> {
            let state = systemctl(user, &["show", "--property=FreezerState", "--value", name])?;
            Ok(is_held(&state, frozen))
        };
        if held()? {
            return Ok(());
        }
        let done = if frozen || user == ToolUser::Agentd {
            run("busctl", &hold_args(user, frozen, name))
        } else {
            run("systemctl", &["--no-ask-password".into(), "start".into(), thawer(name)?.into()])
        };
        match done {
            Ok(_) => Ok(()),
            Err(_) if held().unwrap_or(false) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// The polkit rule lets daffy stop a `daffy-sub-<n>` unit. `systemctl
    /// stop` waits until the unit is gone, and a unit that is not loaded
    /// is no error.
    fn stop(&self, name: &str, user: ToolUser) -> io::Result<()> {
        systemctl(user, &["stop", service(name).as_str()]).map(drop)
    }

    /// With a tool user the output directory is root's: the root helper
    /// removes it, and resets the unit if it failed. Without one it is agentd's job directory, which
    /// `Jobs::discard` removes itself.
    fn discard(&self, name: &str, user: ToolUser) -> io::Result<()> {
        if user == ToolUser::Agentd {
            return Ok(());
        }
        let unit = cleaner(step_of(name)?);
        run("systemctl", &["--no-ask-password".into(), "start".into(), unit.into()]).map(drop)
    }
}

#[cfg(test)]
mod tests;
