//! Tests of [`super`]: the arguments agentd gives systemd, and the job file.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use daffy_core::background::{MainEnd, Outcome, Unit};
use daffy_core::definition;
use daffy_core::tools::ToolUser;

use super::{
    WRAPPER, cleaner, hold_args, is_held, launch_args, make_output_dir, parse_outcome, start_args,
    step_of, thawer, write_spec,
};

fn unit(user: ToolUser) -> Unit {
    let def = definition::parse(
        "name = \"a\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
         [tools.background]\nmax_runtime = \"2h\"\nmemory_max = \"2GB\"\ncpu_quota = \"50%\"\n",
    )
    .unwrap_or_else(|e| panic!("{}", definition::render(&e)));
    Unit {
        name: "daffy-bg-12".into(),
        command: "make test".into(),
        workdir: "/home/agent".into(),
        env: [("PATH", "/run/current-system/sw/bin"), ("TMPDIR", "/var/tmp")]
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect(),
        user,
        job: "/var/lib/daffy/bg/12/job".into(),
        output: "/var/lib/daffy-bg/12/output".into(),
        exit_code: "/var/lib/daffy-bg/12/exit_code".into(),
        limits: def.tools.background,
    }
}

fn strings(user: ToolUser) -> Vec<String> {
    start_args(&unit(user)).into_iter().map(|a| a.into_string().unwrap()).collect()
}

#[test]
fn a_job_of_the_tool_user_is_a_system_unit_with_its_uid_limits_and_files() {
    let args = strings(uid(901, 901));
    let head: Vec<&str> = args.iter().map(String::as_str).take(15).collect();
    assert_eq!(
        head,
        [
            // Not --collect: a failed unit keeps its Result= for agentd.
            "--quiet",
            "--unit=daffy-bg-12",
            "--uid=901",
            "--gid=901",
            "--working-directory=/home/agent",
            "--property=RuntimeMaxSec=7200",
            "--property=MemoryMax=2147483648",
            "--property=CPUQuota=50%",
            "--property=NoNewPrivileges=yes",
            "--property=StandardInput=null",
            "--property=StandardOutput=truncate:/var/lib/daffy-bg/12/output",
            "--property=StandardError=truncate:/var/lib/daffy-bg/12/exit_code",
            "--setenv=PATH=/run/current-system/sw/bin",
            "--setenv=TMPDIR=/var/tmp",
            "--",
        ]
    );
    assert_eq!(
        args[15..],
        ["bash", "--noprofile", "--norc", "-c", WRAPPER, "daffy-bg", "make test"]
    );
}

#[test]
fn a_job_with_no_tool_user_runs_in_agentd_s_user_manager() {
    let args = strings(ToolUser::Agentd);
    assert_eq!(args[..3], ["--user", "--quiet", "--collect"]);
    assert!(!args.iter().any(|a| a.starts_with("--uid")));
}

#[test]
fn only_a_failed_unit_has_an_outcome_from_systemctl_show() {
    let show = |active: &str, code: &str, status: &str| {
        parse_outcome(&format!(
            "ActiveState={active}\nResult=oom-kill\nExecMainCode={code}\nExecMainStatus={status}\n"
        ))
    };
    let oom = Outcome { result: "oom-kill".into(), main: Some(MainEnd::Signal(9)) };
    assert_eq!(show("failed", "2", "9"), Some(oom));
    assert_eq!(show("failed", "1", "3").unwrap().main, Some(MainEnd::Exited(3)));
    assert_eq!(show("failed", "3", "6").unwrap().main, Some(MainEnd::Signal(6)));
    assert_eq!(show("failed", "0", "0").unwrap().main, None, "the main process never ran");
    for active in ["active", "inactive", "deactivating"] {
        assert_eq!(show(active, "2", "9"), None);
    }
    // A unit that is not loaded: `systemctl show` still answers, inactive.
    assert_eq!(parse_outcome("ActiveState=inactive\nResult=success\n"), None);
}

fn uid(uid: u32, gid: u32) -> ToolUser {
    ToolUser::Uid { uid, gid, exec: Path::new("/x/exec"), io: Path::new("/x/agentd") }
}

/// A job of step 12 under `data`, with its job file written as
/// `Systemd::start` writes it, and its output under `data/out`.
fn job_file(data: &Path) -> Unit {
    let mut u = unit(uid(901, 901));
    u.job = data.join("bg/12/job");
    u.output = data.join("out/12/output");
    u.exit_code = data.join("out/12/exit_code");
    std::fs::create_dir_all(data.join("bg/12")).unwrap();
    write_spec(&u).unwrap();
    u
}

fn launch(data: &Path, user: ToolUser, step: &str) -> std::io::Result<Vec<String>> {
    let args = launch_args(data, &data.join("out"), user, step)?;
    Ok(args.into_iter().map(|a| a.into_string().unwrap()).collect())
}

#[test]
fn the_root_helper_starts_the_job_that_agentd_wrote() {
    let dir = tempfile::tempdir().unwrap();
    let u = job_file(dir.path());
    let want: Vec<String> = start_args(&u).into_iter().map(|a| a.into_string().unwrap()).collect();
    assert!(want.contains(&"--setenv=TMPDIR=/var/tmp".to_owned()), "{want:?}");
    assert_eq!(launch(dir.path(), uid(901, 901), "12").unwrap(), want);
}

#[test]
fn a_job_gets_each_variable_that_systemd_can_hold() {
    use std::os::unix::ffi::OsStringExt as _;
    let mut u = unit(ToolUser::Agentd);
    u.env = [
        ("LANG", b"C.UTF-8".to_vec()),
        ("_X1", b"two\nlines\tand a tab".to_vec()),
        ("1BAD", b"x".to_vec()),
        ("BAD-NAME", b"x".to_vec()),
        ("CTRL", b"a\x1bb".to_vec()),
        ("BYTES", vec![0xff]),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), std::ffi::OsString::from_vec(v)))
    .collect();
    let set: Vec<String> = start_args(&u)
        .into_iter()
        .map(|a| a.into_string().unwrap())
        .filter(|a| a.starts_with("--setenv="))
        .collect();
    assert_eq!(set, ["--setenv=LANG=C.UTF-8", "--setenv=_X1=two\nlines\tand a tab"]);
}

#[test]
fn the_helper_takes_the_user_and_paths_from_its_arguments_not_the_job_file() {
    let dir = tempfile::tempdir().unwrap();
    job_file(dir.path());
    let other = uid(902, 903);
    let args = launch(dir.path(), other, "12").unwrap();
    assert!(args.contains(&"--uid=902".to_owned()) && args.contains(&"--gid=903".to_owned()));
    let out = format!(
        "--property=StandardOutput=truncate:{}",
        dir.path().join("out/12/output").display()
    );
    assert!(args.contains(&out), "{args:?}");
    assert!(args.contains(&"--unit=daffy-bg-12".to_owned()));
}

#[test]
fn a_job_file_that_names_a_user_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    job_file(dir.path());
    let file = dir.path().join("bg/12/job");
    let mut spec: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    spec["uid"] = 0.into();
    std::fs::write(&file, spec.to_string()).unwrap();
    let e = launch(dir.path(), uid(901, 901), "12").unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{e}");
    assert!(e.to_string().contains("uid"), "{e}");
}

#[test]
fn the_helper_refuses_no_tool_user_a_bad_step_and_a_missing_job_file() {
    let dir = tempfile::tempdir().unwrap();
    job_file(dir.path());
    for (user, step) in
        [(ToolUser::Agentd, "12"), (uid(901, 901), "12; id"), (uid(901, 901), "../12")]
    {
        let e = launch(dir.path(), user, step).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{step}: {e}");
    }
    let e = launch(dir.path(), uid(901, 901), "13").unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{e}");
}

#[test]
fn a_job_file_that_is_a_symlink_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    job_file(dir.path());
    let file = dir.path().join("bg/12/job");
    std::fs::rename(&file, dir.path().join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("elsewhere"), &file).unwrap();
    let e = launch(dir.path(), uid(901, 901), "12").unwrap_err();
    assert!(e.to_string().contains("bg/12/job"), "{e}");
}

#[test]
fn job_files_go_only_in_a_directory_that_only_root_can_write() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    let link = dir.path().join("link");
    std::fs::create_dir(&out).unwrap();
    std::os::unix::fs::symlink(&out, &link).unwrap();
    let root = nix::unistd::getuid().is_root();
    assert_eq!(make_output_dir(&out, "12").is_ok(), root, "owned by this uid");
    assert_eq!(out.join("12").exists(), root);
    let e = make_output_dir(&link, "13").unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "{e}");
    std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o775)).unwrap();
    let e = make_output_dir(&out, "14").unwrap_err();
    assert!(e.to_string().contains("only root can write"), "{e}");
    assert!(!out.join("14").exists());
    let e = make_output_dir(&dir.path().join("missing"), "15").unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{e}");
}

#[test]
fn a_hold_calls_the_manager_directly_with_the_full_unit_name() {
    let call = hold_args(uid(901, 901), true, "daffy-bg-12");
    assert_eq!(call[0], "--allow-interactive-authorization=no");
    assert_eq!(call[call.len() - 3..], ["FreezeUnit", "s", "daffy-bg-12.service"]);
    let call = hold_args(ToolUser::Agentd, false, "daffy-bg-12");
    assert_eq!(call[0], "--user");
    assert_eq!(call[call.len() - 3..], ["ThawUnit", "s", "daffy-bg-12.service"]);
    let call = hold_args(ToolUser::Agentd, true, "daffy-bg-12.service");
    assert_eq!(call[call.len() - 1], "daffy-bg-12.service");
}

#[test]
fn only_the_settled_freezer_state_is_the_hold() {
    assert!(is_held("frozen\n", true) && is_held("running\n", false));
    for state in ["freezing", "thawing", "frozen-by-parent", "running"] {
        assert!(!is_held(state, true), "{state}");
    }
    assert!(!is_held("frozen", false));
}

#[test]
fn a_thaw_and_a_clean_of_a_job_start_the_root_helpers_of_its_step() {
    assert_eq!(thawer("daffy-bg-12").unwrap(), "daffy-bg-thaw@12.service");
    assert_eq!(thawer("daffy-sub-lead-7").unwrap(), "daffy-sub-thaw@lead-7.service");
    assert_eq!(cleaner(step_of("daffy-bg-12").unwrap()), "daffy-bg-clean@12.service");
    assert_eq!(step_of("sshd").unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
}

/// Runs the wrapper as systemd would: stdout to `output`, stderr to
/// `exit_code`.
fn wrapper(dir: &Path, command: &str) -> std::process::Child {
    let out = std::fs::File::create(dir.join("output")).unwrap();
    let code = std::fs::File::create(dir.join("exit_code")).unwrap();
    Command::new("bash")
        .args(["--noprofile", "--norc", "-c", WRAPPER, "daffy-bg", command])
        .stdout(out)
        .stderr(code)
        .spawn()
        .unwrap()
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap()
}

#[test]
fn the_wrapper_writes_the_output_in_order_then_the_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let cmd = "echo out1; echo err1 >&2; printf out2; exit 3";
    assert!(wrapper(dir.path(), cmd).wait().unwrap().success());
    assert_eq!(read(dir.path(), "output"), "out1\nerr1\nout2");
    assert_eq!(read(dir.path(), "exit_code"), "3\n");
}

#[test]
fn a_sigterm_to_the_job_still_gives_an_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = wrapper(dir.path(), "echo started; sleep 10");
    let output = dir.path().join("output");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::fs::read_to_string(&output).unwrap_or_default().is_empty() {
        assert!(std::time::Instant::now() < deadline, "the job did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    // systemd sends SIGTERM to every process of the unit.
    let wrapper = nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap());
    nix::sys::signal::kill(wrapper, nix::sys::signal::Signal::SIGTERM).unwrap();
    let pkill = Command::new("pkill").args(["-TERM", "-P", &child.id().to_string()]).status();
    assert!(pkill.unwrap().success());
    assert!(child.wait().unwrap().success());
    assert_eq!(read(dir.path(), "output"), "started\n");
    assert_eq!(read(dir.path(), "exit_code"), "143\n");
}
