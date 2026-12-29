//! The process protocol: input, environment, errors, timeouts, notify.

use std::time::{Duration, Instant};

use super::*;
use crate::hooks::{HookPoint, Verdict};
use crate::process::group_alive;

#[test]
fn a_hook_that_sleeps_past_its_timeout_is_killed_and_its_on_error_applies() {
    let fx = Fixture::new();
    let cmd = fx.script("slow", "sleep 60 & sleep 60");
    let hooks = fx.hooks(&sh_hook("pre_step", "slow", &cmd, "timeout = \"3s\""));
    let start = Instant::now();
    let gate = hooks.run_gate(HookPoint::PreStep, &bash_step());
    // Bounds that hold under any machine load: the gate waited out the 3 s
    // timeout and did not wait for the hook's 60 s sleeps. The "timed out"
    // error is the proof of the kill; the test below proves the group died.
    let took = start.elapsed();
    assert!(took >= Duration::from_secs(3) && took < Duration::from_secs(30), "{took:?}");
    assert_eq!(gate.verdict, Verdict::Block, "pre_step on_error defaults to block");
    let error = gate.verdicts[0].error.clone().unwrap();
    assert_eq!(error, "timed out after 3s", "no stderr: the hook printed none");
    assert!(gate.reason.contains("on_error verdict is block"), "{}", gate.reason);
}

#[test]
fn a_hook_that_ends_kills_the_process_group_it_leaves_behind() {
    let fx = Fixture::new();
    // The hook writes its pid, the group id, answers at once and leaves a
    // 60 s sleep in its group. The group kill ends that sleep: the gate
    // reads the hook's stdout to EOF, which the sleep holds open, so the
    // gate cannot return before the sleep dies. The hook's 60 s timeout
    // cannot fire first, so no load can decide this test.
    let body = "echo $$ > pid; sleep 60 & echo '{\"verdict\": \"allow\"}'";
    let cmd = fx.script("leaves-a-child", body);
    let hooks = fx.hooks(&sh_hook("pre_step", "leaves-a-child", &cmd, ""));
    let start = Instant::now();
    let gate = hooks.run_gate(HookPoint::PreStep, &bash_step());
    let took = start.elapsed();
    assert_eq!((gate.verdict, gate.verdicts[0].error.as_deref()), (Verdict::Allow, None));
    assert!(took < Duration::from_secs(30), "the 60 s sleep did not outlive the hook: {took:?}");
    let pgid: i32 = fx.read("pid").trim().parse().unwrap();
    assert!(!group_alive(pgid), "process group {pgid} is dead");
}

#[test]
fn a_non_zero_exit_gives_on_error_with_stderr_cut_at_4_kb() {
    let fx = Fixture::new();
    let cmd = fx.script("fails", "head -c 10000 /dev/zero | tr '\\0' e >&2; exit 3");
    let hooks = fx.hooks(&sh_hook("post_step", "fails", &cmd, ""));
    let gate = hooks.run_gate(HookPoint::PostStep, &tool_step("bash", json!({}), Some("out")));
    let v = &gate.verdicts[0];
    assert_eq!(v.verdict, Verdict::Allow, "post_step on_error defaults to allow");
    let error = v.error.as_deref().unwrap();
    assert!(error.starts_with("exit 3; stderr: eee"), "{}", &error[..40]);
    let stderr = error.strip_prefix("exit 3; stderr: ").unwrap();
    assert_eq!(stderr.len(), 4096, "stderr is cut at 4 KB");
}

#[test]
fn bad_json_a_verdict_the_point_does_not_allow_and_a_missing_executable_give_on_error() {
    let fx = Fixture::new();
    let junk = fx.script("junk", "echo not json");
    let wrong = fx.script("wrong", "echo '{\"verdict\": \"drop\"}'");
    let toml = sh_hook("pre_step", "junk", &junk, "on_error = \"allow\"")
        + &sh_hook("pre_step", "wrong", &wrong, "on_error = \"allow\"")
        + &hook("pre_step", "gone", "/nonexistent/hook", "");
    let gate = fx.hooks(&toml).run_gate(HookPoint::PreStep, &bash_step());
    let errors: Vec<&str> = gate.verdicts.iter().map(|v| v.error.as_deref().unwrap()).collect();
    assert!(errors[0].starts_with("bad JSON: "), "{}", errors[0]);
    assert_eq!(errors[1], "bad JSON: verdict drop is not allowed at pre_step. Valid: allow, block");
    assert!(errors[2].starts_with("cannot start /nonexistent/hook: "), "{}", errors[2]);
    assert_eq!(gate.verdict, Verdict::Block, "the third hook's default on_error");
    assert_eq!(gate.hook.as_deref(), Some("gone"));
}

#[test]
fn the_input_of_a_model_step_has_tokens_and_turn_steps_and_no_request() {
    let fx = Fixture::new();
    let cmd = fx.script("budget", "cat > input.json; echo '{\"verdict\": \"allow\"}'");
    let hooks = fx.hooks(&sh_hook("pre_step", "budget", &cmd, ""));
    let _ = hooks.run_gate(HookPoint::PreStep, &model_step());
    let input: Value = serde_json::from_str(&fx.read("input.json")).unwrap();
    assert_eq!(
        input,
        json!({
            "v": 1, "point": "pre_step", "agent": "pm", "now": "2026-01-01T00:00:00Z",
            "step_id": 7, "attempt": 1,
            "step": {"kind": "model", "model": "m", "tokens": 1234, "turn_steps": 5},
            "output": null, "item": null, "continues": null,
        })
    );
}

#[test]
fn a_hook_gets_only_the_minimal_environment_and_runs_in_tools_workdir() {
    let fx = Fixture::new();
    let cmd =
        fx.script("env", "env | sort > env.txt; pwd -P > pwd.txt; echo '{\"verdict\": \"allow\"}'");
    let toml =
        "[hooks]\npath = \"/usr/bin:/bin\"\n".to_owned() + &sh_hook("on_idle", "env", &cmd, "");
    let _ = fx.hooks(&toml).run_gate(HookPoint::OnIdle, &Subject::Idle { continues: 0 });
    let env: Vec<String> = fx
        .read("env.txt")
        .lines()
        .map(str::to_owned)
        .filter(|l| !l.starts_with("PWD=") && !l.starts_with("SHLVL=") && !l.starts_with("_="))
        .collect();
    let home = format!("HOME={}", fx.dir.path().display());
    let want = [
        "DAFFY_AGENT=pm",
        "DAFFY_HOOK_NAME=env",
        "DAFFY_HOOK_POINT=on_idle",
        &home,
        "PATH=/usr/bin:/bin",
    ];
    assert_eq!(env, want);
    let workdir = std::fs::canonicalize(fx.workdir()).unwrap();
    assert_eq!(fx.read("pwd.txt").trim(), workdir.display().to_string());
}

#[test]
fn a_hook_that_writes_100_kb_before_it_reads_stdin_does_not_block() {
    let fx = Fixture::new();
    let body = "printf '{\"verdict\": \"allow\", \"reason\": \"'; head -c 102400 /dev/zero | tr '\\0' a; printf '\"}'; cat >/dev/null";
    let cmd = fx.script("chatty", body);
    let hooks = fx.hooks(&sh_hook("pre_step", "chatty", &cmd, "timeout = \"20s\""));
    let big = "x".repeat(200 * 1024);
    let gate =
        hooks.run_gate(HookPoint::PreStep, &tool_step("bash", json!({"command": big}), None));
    let v = &gate.verdicts[0];
    assert_eq!((v.verdict, v.error.as_deref()), (Verdict::Allow, None));
    assert_eq!(v.reason.len(), 102_400);
}

#[test]
fn stdout_over_1_mb_is_bad_json() {
    let fx = Fixture::new();
    let cmd = fx.script(
        "huge",
        "head -c 1100000 /dev/zero | tr '\\0' ' '; echo '{\"verdict\": \"allow\"}'",
    );
    let gate =
        fx.hooks(&sh_hook("pre_step", "huge", &cmd, "")).run_gate(HookPoint::PreStep, &bash_step());
    assert_eq!(gate.verdicts[0].error.as_deref(), Some("bad JSON: stdout is over 1 MB"));
}

#[test]
fn a_notify_hook_that_sleeps_is_not_waited_for() {
    let fx = Fixture::new();
    let cmd = fx.script("sleepy", "sleep 60");
    let hooks = fx.hooks(&sh_hook("on_start", "sleepy", &cmd, "timeout = \"2s\""));
    let notified = hooks.run_notify(HookPoint::OnStart, &Subject::None);
    // Returned before the hook's timeout: its failure is not reported yet.
    // An order of events, not a wall-clock bound, so build load cannot fail it.
    assert_eq!(fx.lines(), Vec::<String>::new());
    notified.join();
    assert_eq!(fx.lines(), ["hook on_start sleepy failed: timed out after 2s"]);
}

#[test]
fn a_pre_compaction_hook_that_exits_non_zero_is_a_stderr_line_not_a_verdict() {
    let fx = Fixture::new();
    let cmd = fx.script("fails", "echo boom >&2; exit 1");
    let hooks = fx.hooks(&sh_hook("pre_compaction", "fails", &cmd, ""));
    hooks.run_notify(HookPoint::PreCompaction, &Subject::None).join();
    assert_eq!(fx.lines(), ["hook pre_compaction fails failed: exit 1; stderr: boom"]);
}

#[test]
fn a_definition_rejects_on_error_replace() {
    let text = "name = \"pm\"\nrole = \"r\"\nidentity = \"i\"\nmodel = \"m\"\ntimezone = \"UTC\"\n[provider]\nupstream = \"anthropic\"\n[operator]\naddress = \"cli\"\n"
        .to_owned()
        + &hook("post_step", "r", "/bin/true", "on_error = \"replace\"");
    let errors = definition::render(&definition::parse(&text).unwrap_err());
    assert!(errors.contains("hooks.post_step[0].on_error = \"replace\": is not a verdict of this point. Valid: allow."), "{errors}");
}
