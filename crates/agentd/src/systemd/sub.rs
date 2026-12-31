//! Subsession units (`agentd/vm.md`, "A subsession"; `core/children.md`,
//! "Subsession"): the transient unit `daffy-sub-<instance>` runs `agentd
//! subsession --data <dir>` with `Restart=no`. It is its own unit, so it
//! lives on when the parent's agentd restarts.
//!
//! Without a tool user agentd makes the unit in its own user manager. With
//! one, `daffy` may not make a transient unit (polkit cannot see its
//! `User=`): agentd starts the fixed `daffy-sub-start@<instance>.service`,
//! which runs [`launch_subsession`] (`agentd sub-start`) as root. Its
//! arguments, not the job file, give the users, the unit name and the
//! data directory; it takes only the environment from the job file, and
//! that reaches only the unit, which runs as agentd's own user.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

use daffy_core::background::SubUnit;
use daffy_core::children::{SUB_UNIT, check_name};
use daffy_core::tools::tool_env;
use serde::Deserialize;

use super::beneath::read_beneath;
use super::{run, setenv};
use crate::machine_auth::cli::MachineArgs;
use crate::subsession::JOB;

/// What `daffy-sub-start@<instance>.service` gives `agentd sub-start`:
/// the NixOS module sets each of them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Helper<'a> {
    /// The agent's data directory (`/var/lib/daffy`).
    pub data: &'a Path,
    /// agentd's user and group: the unit's `User=` and `Group=`.
    pub user: &'a str,
    pub group: &'a str,
    /// The tool user (`--tool-user` of the subsession).
    pub tool_user: &'a str,
    /// `--operator` of the subsession.
    pub operator: Option<&'a str>,
    /// `--fleetd` of the subsession.
    pub fleetd: Option<&'a str>,
    /// `--machine-key` of the subsession.
    pub machine_key: Option<&'a Path>,
    /// `--machine-name` of the subsession.
    pub machine_name: Option<&'a str>,
}

/// The job file's one field that the root helper reads.
#[derive(Deserialize)]
struct JobEnv {
    /// In the format of `tools::tool_env::VAR`.
    #[serde(default)]
    env: String,
}

fn invalid(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what)
}

/// The instance of the subsession unit `name`: the part after `daffy-sub-`.
fn instance_of(name: &str) -> io::Result<&str> {
    name.strip_prefix(SUB_UNIT).ok_or_else(|| invalid(format!("{name}: not a subsession unit")))
}

/// The fixed unit that starts the subsession unit `name` as root.
pub(super) fn starter(name: &str) -> io::Result<OsString> {
    Ok(format!("daffy-sub-start@{}.service", instance_of(name)?).into())
}

/// The data directory of the subsession `instance` under `data`:
/// `<step_id>` is `<data>/sub/<step_id>`, `<name>-<step_id>` is
/// `<data>/children/<name>/sub/<step_id>`. The step id is the part after
/// the last `-` (`agentd/vm.md`, "Units").
pub(crate) fn data_dir(data: &Path, instance: &str) -> io::Result<PathBuf> {
    let (name, step) = match instance.rsplit_once('-') {
        Some((name, step)) => (Some(name), step),
        None => (None, instance),
    };
    let canonical = step.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == step);
    if !canonical {
        return Err(invalid(format!("instance {instance:?}: {step:?} is not a step id")));
    }
    let Some(name) = name else { return Ok(data.join("sub").join(step)) };
    check_name(name).map_err(|e| invalid(format!("instance {instance:?}: {e}")))?;
    Ok(data.join("children").join(name).join("sub").join(step))
}

/// The `--setenv` arguments of the environment in the job file at `file`.
fn job_env(file: &Path, read: impl Fn(&Path) -> io::Result<Vec<u8>>) -> io::Result<Vec<OsString>> {
    let bad =
        |e: String| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", file.display()));
    let bytes =
        read(file).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", file.display())))?;
    let job: JobEnv = serde_json::from_slice(&bytes).map_err(|e| bad(e.to_string()))?;
    let env = tool_env::decode(OsStr::new(&job.env)).map_err(bad)?;
    Ok(env.iter().filter_map(|(name, value)| setenv(name, value)).collect())
}

/// `-- <agentd> subsession --data <dir>`, then `extra`.
fn command(exe: &Path, dir: &Path, extra: &[(&str, Option<&OsStr>)]) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["--".into(), exe.into(), "subsession".into()];
    args.extend(["--data".into(), dir.into()]);
    for (flag, value) in extra {
        if let Some(value) = value {
            args.extend([OsString::from(flag), OsString::from(value)]);
        }
    }
    args
}

/// The `systemd-run` arguments of `unit` with no tool user, in agentd's
/// user manager, `exe` being agentd.
pub(super) fn start_args(unit: &SubUnit, exe: &Path) -> io::Result<Vec<OsString>> {
    instance_of(&unit.name)?;
    let mut args: Vec<OsString> = ["--user", "--quiet", "--collect"].map(Into::into).into();
    args.push(format!("--unit={}", unit.name).into());
    args.push("--property=Restart=no".into());
    args.extend(job_env(&unit.data.join(JOB), |p| std::fs::read(p))?);
    let extra = [
        ("--fleetd", unit.fleetd.as_deref().map(OsStr::new)),
        ("--machine-key", unit.machine_key.as_deref().map(Path::as_os_str)),
        ("--machine-name", unit.machine_name.as_deref().map(OsStr::new)),
    ];
    args.extend(command(exe, &unit.data, &extra));
    Ok(args)
}

/// The `systemd-run` arguments of [`launch_subsession`], `exe` being
/// agentd. The unit has the user, the groups and the bounding set of
/// `agentd.service`; the job file, a regular file with no symlink on its
/// way below `<data>`, gives only its environment.
pub(super) fn helper_args(h: &Helper<'_>, instance: &str, exe: &Path) -> io::Result<Vec<OsString>> {
    let dir = data_dir(h.data, instance)?;
    let mut args: Vec<OsString> = Vec::new();
    for a in [
        "--quiet".to_owned(),
        "--collect".to_owned(),
        format!("--unit={SUB_UNIT}{instance}"),
        format!("--uid={}", h.user),
        format!("--gid={}", h.group),
        format!("--property=SupplementaryGroups={} {}", h.user, h.tool_user),
        "--property=CapabilityBoundingSet=CAP_SETUID CAP_SETGID CAP_SETPCAP".to_owned(),
        "--property=Restart=no".to_owned(),
        "--property=KillMode=mixed".to_owned(),
        "--property=UMask=0077".to_owned(),
    ] {
        args.push(a.into());
    }
    args.extend(job_env(&dir.join(JOB), |p| read_beneath(h.data, p))?);
    let extra = [
        ("--tool-user", Some(OsStr::new(h.tool_user))),
        ("--operator", h.operator.map(OsStr::new)),
        ("--fleetd", h.fleetd.map(OsStr::new)),
        ("--machine-key", h.machine_key.map(Path::as_os_str)),
        ("--machine-name", h.machine_name.map(OsStr::new)),
    ];
    args.extend(command(exe, &dir, &extra));
    Ok(args)
}

/// `agentd sub-start`'s arguments: the NixOS module sets each of them.
#[derive(clap::Args)]
pub(crate) struct SubStart {
    /// The agent's data directory
    #[arg(long, value_name = "DIR")]
    data: PathBuf,
    /// agentd's user: the unit's User=
    #[arg(long, value_name = "USER")]
    user: String,
    /// agentd's group: the unit's Group=
    #[arg(long, value_name = "GROUP")]
    group: String,
    /// The user that runs the subsession's tools
    #[arg(long, value_name = "USER")]
    tool_user: String,
    /// The only user the subsession's control socket answers
    #[arg(long, value_name = "USER")]
    operator: Option<String>,
    /// fleetd's URL through the fleetd integration
    #[arg(long, value_name = "URL")]
    fleetd: Option<String>,
    /// Sign fleetd `:8081` requests for the subsession
    #[command(flatten)]
    machine: MachineArgs,
    /// `<step_id>`, or `<name>-<step_id>` for a subagent's subsession
    instance: String,
}

impl SubStart {
    /// Runs [`launch_subsession`]; its failure is one line on `err`.
    pub(crate) fn run(&self, err: &mut dyn std::io::Write) -> u8 {
        let h = Helper {
            data: &self.data,
            user: &self.user,
            group: &self.group,
            tool_user: &self.tool_user,
            operator: self.operator.as_deref(),
            fleetd: self.fleetd.as_deref(),
            machine_key: self.machine.machine_key.as_deref(),
            machine_name: self.machine.machine_name.as_deref(),
        };
        match launch_subsession(&h, &self.instance) {
            Ok(()) => crate::exit::OK,
            Err(e) => {
                let _ = writeln!(err, "agentd: sub-start {}: {e}", self.instance);
                crate::exit::ERROR
            }
        }
    }
}

/// `agentd sub-start ... <instance>`, as root in
/// `daffy-sub-start@<instance>.service`: starts the unit
/// `daffy-sub-<instance>` of the subsession whose job file agentd wrote.
///
/// # Errors
///
/// An instance that is not `[<name>-]<step_id>`, a missing or bad job file
/// (a symlink too), or `systemd-run` fails.
pub(crate) fn launch_subsession(h: &Helper<'_>, instance: &str) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    run("systemd-run", &helper_args(h, instance, &exe)?).map(drop)
}

#[cfg(test)]
mod tests {
    use daffy_core::tools::ToolUser;

    use super::*;

    fn strings(args: Vec<OsString>) -> Vec<String> {
        args.into_iter().map(|a| a.into_string().unwrap()).collect()
    }

    /// A job file in `dir` whose environment is `PATH=/bin`.
    fn job(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        let env = [("PATH".into(), "/bin".into())].into_iter().collect();
        let text = serde_json::json!({"env": tool_env::encode(&env), "task": "t"});
        std::fs::write(dir.join(JOB), text.to_string()).unwrap();
    }

    #[test]
    fn an_instance_names_the_data_directory_of_the_subsession() {
        let data = Path::new("/var/lib/daffy");
        assert_eq!(data_dir(data, "12").unwrap(), data.join("sub/12"));
        assert_eq!(data_dir(data, "lead-7").unwrap(), data.join("children/lead/sub/7"));
        assert_eq!(data_dir(data, "my-lead-7").unwrap(), data.join("children/my-lead/sub/7"));
        for bad in ["", "0", "07", "+7", "lead", "../7", "x/y-7", "Lead-7", "sub-x-7", "7; id"] {
            let e = data_dir(data, bad).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{bad}: {e}");
        }
        assert_eq!(starter("daffy-sub-lead-7").unwrap(), "daffy-sub-start@lead-7.service");
        assert!(starter("daffy-bg-7").is_err());
    }

    #[test]
    fn the_root_helper_runs_agentd_subsession_as_agentd_s_user_with_no_restart() {
        let dir = tempfile::tempdir().unwrap();
        job(&dir.path().join("sub/12"));
        let h = Helper {
            data: dir.path(),
            user: "daffy",
            group: "daffy-op",
            tool_user: "agent",
            operator: Some("exedev"),
            fleetd: None,
            machine_key: None,
            machine_name: None,
        };
        let args = strings(helper_args(&h, "12", Path::new("/bin/agentd")).unwrap());
        let sub = dir.path().join("sub/12").display().to_string();
        let want = [
            "--quiet",
            "--collect",
            "--unit=daffy-sub-12",
            "--uid=daffy",
            "--gid=daffy-op",
            "--property=SupplementaryGroups=daffy agent",
            "--property=CapabilityBoundingSet=CAP_SETUID CAP_SETGID CAP_SETPCAP",
            "--property=Restart=no",
            "--property=KillMode=mixed",
            "--property=UMask=0077",
            "--setenv=PATH=/bin",
            "--",
            "/bin/agentd",
            "subsession",
            "--data",
            &sub,
            "--tool-user",
            "agent",
            "--operator",
            "exedev",
        ];
        assert_eq!(args, want);
        let e = helper_args(&h, "13", Path::new("/bin/agentd")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound, "{e}");
    }

    #[test]
    fn the_root_helper_refuses_a_job_file_that_is_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("children/lead/sub/7");
        job(&sub);
        std::fs::rename(sub.join(JOB), dir.path().join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), sub.join(JOB)).unwrap();
        let h = Helper {
            data: dir.path(),
            user: "daffy",
            group: "daffy-op",
            tool_user: "agent",
            operator: None,
            fleetd: None,
            machine_key: None,
            machine_name: None,
        };
        let e = helper_args(&h, "lead-7", Path::new("/bin/agentd")).unwrap_err();
        assert!(e.to_string().contains("sub/7/job.json"), "{e}");
    }

    #[test]
    fn with_no_tool_user_agentd_starts_the_unit_in_its_own_user_manager() {
        let dir = tempfile::tempdir().unwrap();
        job(dir.path());
        let unit = SubUnit {
            name: "daffy-sub-12".into(),
            data: dir.path().to_owned(),
            user: ToolUser::Agentd,
            fleetd: Some("http://fleetd".into()),
            machine_key: None,
            machine_name: None,
        };
        let args = strings(start_args(&unit, Path::new("/bin/agentd")).unwrap());
        let data = dir.path().display().to_string();
        let want = [
            "--user",
            "--quiet",
            "--collect",
            "--unit=daffy-sub-12",
            "--property=Restart=no",
            "--setenv=PATH=/bin",
            "--",
            "/bin/agentd",
            "subsession",
            "--data",
            &data,
            "--fleetd",
            "http://fleetd",
        ];
        assert_eq!(args, want);
    }
}
