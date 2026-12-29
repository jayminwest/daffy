//! `bash`. These tests run real processes; the timeout test waits 1 s of
//! wall time, because a process timeout is wall time.

use std::time::{Duration, Instant};

use serde_json::json;

use super::{Fixture, tools_config};
use crate::process::group_alive;
use crate::tools::{Bash, ToolUser};

fn bash() -> Bash {
    Bash::new(&tools_config(""), ToolUser::Agentd, None)
}

#[test]
fn bash_with_timeout_1s_and_sleep_10_kills_the_group_after_1s() {
    let fx = Fixture::new();
    let start = Instant::now();
    // The spec's `sleep 10`, longer: the sleeps outlive group_alive's wait.
    let err = fx
        .run(&bash(), &json!({"command": "echo $$; sleep 60 & sleep 60", "timeout": 1}))
        .unwrap_err();
    // Bounds that hold under any machine load: the run waited out the 1 s
    // timeout and did not wait for the 60 s sleep. The "timed out" error and
    // the dead group below are the proof of the kill.
    let took = start.elapsed();
    assert!(took >= Duration::from_secs(1) && took < Duration::from_secs(30), "{took:?}");
    assert!(err.0.ends_with("\ntimed out after 1s"), "{err}");
    let pgid: i32 = err.0.lines().next().unwrap().parse().unwrap();
    assert!(!group_alive(pgid), "process group {pgid} is dead");
}

#[test]
fn bash_that_writes_stdout_and_stderr_in_turn_keeps_the_order() {
    let fx = Fixture::new();
    let cmd = "echo out1; echo err1 >&2; echo out2; echo err2 >&2";
    let out = fx.run(&bash(), &json!({"command": cmd})).unwrap();
    assert_eq!(out.text, "out1\nerr1\nout2\nerr2\nexit 0");
}

#[test]
fn a_non_zero_exit_is_an_error_with_the_output_and_exit_line() {
    let fx = Fixture::new();
    let err = fx.run(&bash(), &json!({"command": "printf partial; exit 3"})).unwrap_err();
    assert_eq!(err.0, "partial\nexit 3");
    let killed = fx.run(&bash(), &json!({"command": "kill -9 $$"})).unwrap_err();
    assert_eq!(killed.0, "exit 137");
}

#[test]
fn bash_runs_in_the_workdir_with_no_state_and_no_stdin() {
    let fx = Fixture::new();
    let out = fx.run(&bash(), &json!({"command": "pwd; cat; echo done"})).unwrap();
    let dir = fx.workdir().canonicalize().unwrap();
    assert_eq!(out.text, format!("{}\ndone\nexit 0", dir.display()));
    fx.run(&bash(), &json!({"command": "export X=1; cd /"})).unwrap();
    let next = fx.run(&bash(), &json!({"command": "echo \"[$X]\"; pwd"})).unwrap();
    assert_eq!(next.text, format!("[]\n{}\nexit 0", dir.display()));
}

#[test]
fn a_child_left_behind_dies_with_the_step() {
    let fx = Fixture::new();
    let out = fx.run(&bash(), &json!({"command": "echo $$; sleep 30 >/dev/null 2>&1 &"})).unwrap();
    let pgid: i32 = out.text.lines().next().unwrap().parse().unwrap();
    assert!(!group_alive(pgid), "process group {pgid} is dead");
}

#[test]
fn timeout_over_the_max_and_background_with_no_units_are_errors_that_name_the_fix() {
    let fx = Fixture::new();
    let tool =
        Bash::new(&tools_config("[tools.bash]\nmax_timeout = \"60s\""), ToolUser::Agentd, None);
    let err = fx.run(&tool, &json!({"command": "true", "timeout": 61})).unwrap_err();
    assert_eq!(
        err.0,
        "timeout 1m1s is over tools.bash.max_timeout (1m). Give a timeout of at most 60 s."
    );
    let bg = fx.run(&tool, &json!({"command": "true", "background": true})).unwrap_err();
    assert_eq!(
        bg.0,
        "background runs need systemd, and this agentd has none. Run the command without background."
    );
}

#[cfg(target_os = "linux")]
#[test]
fn bash_without_a_tool_user_runs_with_no_new_privs() {
    let fx = Fixture::new();
    let out = fx.run(&bash(), &json!({"command": "grep NoNewPrivs /proc/self/status"})).unwrap();
    assert_eq!(out.text, "NoNewPrivs:\t1\nexit 0");
}
