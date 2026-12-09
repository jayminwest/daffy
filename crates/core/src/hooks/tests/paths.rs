//! `check_paths`: a hook that the agent can write is a definition error.

use std::os::unix::fs::MetadataExt as _;

use super::*;
use crate::hooks::{Trust, check_paths};

/// Trust root and the test's own user, who owns the temp dir.
fn trust(fx: &Fixture) -> Trust {
    let me = std::fs::metadata(fx.dir.path()).unwrap().uid();
    Trust { owners: vec![0, me], workdir: fx.workdir() }
}

fn errors(fx: &Fixture, toml: &str) -> Vec<String> {
    check_paths(&definition(toml).hooks, &trust(fx)).iter().map(ToString::to_string).collect()
}

fn chmod(path: &str, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_safe_hook_and_a_hook_found_in_hooks_path_pass() {
    let fx = Fixture::new();
    let cmd = fx.script("ok", "true");
    let toml = "[hooks]\npath = \"/usr/bin:/bin\"\n".to_owned()
        + &hook("pre_step", "ok", &cmd, "")
        + &hook("on_start", "sh", "sh", "");
    assert_eq!(errors(&fx, &toml), Vec::<String>::new());
}

#[test]
fn a_hook_whose_cmd_0_is_in_tools_workdir_is_rejected_with_its_path() {
    let fx = Fixture::new();
    let path = fx.workdir().join("hook");
    std::fs::write(&path, "#!/bin/sh\n").unwrap();
    let cmd = path.display().to_string();
    let errors = errors(&fx, &hook("pre_step", "mine", &cmd, ""));
    assert_eq!(errors.len(), 1);
    assert!(
        errors[0].starts_with(&format!("hooks.pre_step[0].cmd[0] = \"{cmd}\": ")),
        "{}",
        errors[0]
    );
    let real = std::fs::canonicalize(&path).unwrap();
    assert!(
        errors[0].contains(&format!("{} is in tools.workdir", real.display())),
        "{}",
        errors[0]
    );
}

#[test]
fn a_writable_script_argument_of_an_interpreter_is_rejected() {
    let fx = Fixture::new();
    let script = fx.script("check.py", "true");
    chmod(&script, 0o666);
    let toml =
        format!("[[hooks.pre_step]]\nname = \"py\"\ncmd = [\"/bin/sh\", \"{script}\", \"-v\"]\n");
    let errors = errors(&fx, &toml);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("hooks.pre_step[0].cmd[1]"), "{}", errors[0]);
    assert!(errors[0].contains("is writable by group or others: mode 666"), "{}", errors[0]);
}

#[test]
fn a_hook_script_whose_interpreter_the_agent_can_write_is_rejected() {
    let fx = Fixture::new();
    let interp = fx.script("interp", "true");
    chmod(&interp, 0o777);
    let path = fx.dir.path().join("bin/uses-interp");
    std::fs::write(&path, format!("#!{interp} -x\n")).unwrap();
    let cmd = path.display().to_string();
    let errors = errors(&fx, &hook("on_idle", "i", &cmd, ""));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("its #! interpreter: "), "{}", errors[0]);
    assert!(errors[0].contains("interp (owner uid"), "{}", errors[0]);
}

#[test]
fn a_hook_owned_by_another_user_or_missing_is_rejected() {
    let fx = Fixture::new();
    let cmd = fx.script("ok", "true");
    let root_only = Trust::root(fx.workdir());
    let errs = check_paths(&definition(&hook("pre_step", "x", &cmd, "")).hooks, &root_only);
    let me = std::fs::metadata(&cmd).unwrap().uid();
    assert!(
        errs[0].to_string().contains(&format!("is owned by uid {me}, which the agent can write"))
    );
    let missing = errors(&fx, &hook("pre_step", "gone", "/nonexistent/hook", ""));
    assert!(missing[0].contains("/nonexistent/hook cannot be read"), "{missing:?}");
    let not_in_path = errors(&fx, &hook("pre_step", "np", "no-such-hook", ""));
    assert!(not_in_path[0].contains("no-such-hook is not in hooks.path"), "{not_in_path:?}");
}
