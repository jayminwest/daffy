//! The tool user's two programs (`agentd/vm.md`, "How a tool runs as
//! `agent`"), as built: `daffy-tool-exec` refuses to run anything when it
//! cannot drop (off a VM: no config, no capability), and the file tools
//! through `agentd tool-io` give what they give in place. The real drop is
//! the NixOS VM test's.

use std::path::Path;

use daffy_core::definition;
use daffy_core::tools::{Bash, Edit, PlainFiles, Read, StepCtx, Tool, ToolUser, Write};
use daffy_core::{FakeClock, Seq};
use serde_json::json;

#[test]
fn the_helper_runs_nothing_when_it_cannot_drop() {
    let dir = tempfile::tempdir().unwrap();
    let ran = dir.path().join("ran");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_daffy-tool-exec"))
        .arg("touch")
        .arg(&ran)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(125), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.starts_with("daffy-tool-exec: cannot become the tool user: "), "{err}");
    assert!(!ran.exists());
    let usage = std::process::Command::new(env!("CARGO_BIN_EXE_daffy-tool-exec")).output().unwrap();
    assert_eq!(usage.status.code(), Some(2), "{usage:?}");
}

/// A tool user that is this process's own uid: the helper does what the
/// real one does after the drop (`testing::tool_exec`), and the io program
/// is agentd.
fn this_user() -> ToolUser {
    ToolUser::Uid {
        uid: nix::unistd::getuid().as_raw(),
        gid: nix::unistd::getgid().as_raw(),
        exec: daffy_core::testing::tool_exec(),
        io: Path::new(env!("CARGO_BIN_EXE_agentd")),
    }
}

#[test]
fn the_file_tools_through_tool_io_give_what_they_give_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let user = this_user();
    let clock = FakeClock::default();
    let ctx = StepCtx {
        step_id: Seq(3),
        attempt: 1,
        workdir: dir.path(),
        clock: &clock,
        files: &PlainFiles,
    };
    let out = Write::new(user).run(&json!({"path": "a.txt", "content": "one\ntwo\n"}), &ctx);
    assert_eq!(
        out.unwrap().text,
        format!("wrote 8 bytes to {}", dir.path().join("a.txt").display())
    );
    let out = Edit::new(user).run(&json!({"path": "a.txt", "old": "two", "new": "three"}), &ctx);
    assert!(out.unwrap().text.starts_with("edited "));
    let out = Read::new(user).run(&json!({"path": "a.txt"}), &ctx).unwrap();
    assert!(out.text.ends_with("     1\tone\n     2\tthree"), "{}", out.text);
    let err = Read::new(user).run(&json!({"path": "missing"}), &ctx).unwrap_err();
    assert!(err.0.ends_with("missing does not exist. Check the path; a relative path starts at the working directory."), "{err}");
    assert_eq!(user.check_writable(dir.path()), Ok(()));
    let err = user.check_writable(&dir.path().join("missing")).unwrap_err();
    assert!(err.starts_with("the tool user (uid "), "{err}");
    let def = definition::parse(
        "name = \"a\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n",
    )
    .unwrap_or_else(|e| panic!("{}", definition::render(&e)));
    let bash = Bash::new(&def.tools, user, None);
    let out = bash.run(&json!({"command": "cat a.txt; echo $0"}), &ctx).unwrap();
    assert_eq!(out.text, "one\nthree\nbash\nexit 0");
}

#[test]
fn bash_runs_in_tools_workdir_entered_by_the_helper_and_names_one_it_cannot_enter() {
    let dir = tempfile::tempdir().unwrap();
    let def = definition::parse(
        "name = \"a\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n",
    )
    .unwrap_or_else(|e| panic!("{}", definition::render(&e)));
    let bash = Bash::new(&def.tools, this_user(), None);
    let clock = FakeClock::default();
    let ctx = |workdir| StepCtx {
        step_id: Seq(3),
        attempt: 1,
        workdir,
        clock: &clock,
        files: &PlainFiles,
    };
    // The helper gets the directory in DAFFY_TOOL_CWD, the tool does not.
    let command = json!({"command": "pwd -P; echo \"cwd=${DAFFY_TOOL_CWD-unset}\""});
    let out = bash.run(&command, &ctx(dir.path())).unwrap();
    let real = dir.path().canonicalize().unwrap();
    assert_eq!(out.text, format!("{}\ncwd=unset\nexit 0", real.display()));
    let gone = dir.path().join("gone");
    let err = bash.run(&command, &ctx(&gone)).unwrap_err();
    assert!(err.0.ends_with("exit 126"), "{err}");
}

#[test]
fn the_tracker_s_reads_through_tool_io_give_what_they_give_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    std::fs::write(&a, "hello\n").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&a, &link).unwrap();
    let paths = [a.clone(), dir.path().join("gone"), dir.path().to_owned()];
    for max in [1 << 20, 2] {
        assert_eq!(this_user().seen(&link, max), ToolUser::Agentd.seen(&link, max));
    }
    let (resolved, _) = this_user().seen(&link, 1 << 20).unwrap();
    assert_eq!(resolved, a.canonicalize().unwrap());
    assert_eq!(this_user().stats(&paths), ToolUser::Agentd.stats(&paths));
    assert!(this_user().stats(&paths).unwrap()[0].is_some_and(|s| s.size == 6));
    assert_eq!(this_user().stats(&paths).unwrap()[1..], [None, None]);
    assert_eq!(this_user().bytes(&a), ToolUser::Agentd.bytes(&a));
    assert_eq!(this_user().bytes(&a).unwrap().unwrap().0, b"hello\n");
    assert_eq!(this_user().bytes(&dir.path().join("gone")), Ok(None));
    let err = this_user().seen(&dir.path().join("gone"), 1).unwrap_err();
    assert!(err.starts_with("cannot view "), "{err}");
}

#[test]
fn a_bash_step_s_leftover_process_is_killed_as_the_tool_user() {
    let dir = tempfile::tempdir().unwrap();
    let def = definition::parse(
        "name = \"a\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n",
    )
    .unwrap_or_else(|e| panic!("{}", definition::render(&e)));
    let clock = FakeClock::default();
    let ctx = StepCtx {
        step_id: Seq(3),
        attempt: 1,
        workdir: dir.path(),
        clock: &clock,
        files: &PlainFiles,
    };
    let bash = Bash::new(&def.tools, this_user(), None);
    let start = std::time::Instant::now();
    let out = bash.run(&json!({"command": "sleep 300 & echo $!"}), &ctx).unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(60), "the step waited for sleep");
    let pid: i32 = out.text.lines().next().unwrap().parse().unwrap();
    let alive = || nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while alive() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!alive(), "sleep {pid} outlived its step");
}
