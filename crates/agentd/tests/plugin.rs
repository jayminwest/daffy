//! JS plug-ins in `agentd codemode` as built (`core/harness.md`, "Tests"):
//! the child agentd starts for each run, as agentd's own user on a laptop.
//! The timeout counts from the spawn, so the run that must end has a long
//! one and only the loop has a short one.

use std::time::{Duration, Instant};

use agentd::codemode::{Launch, RUNTIME};
use agentd::plugin::Sandbox;
use daffy_core::plugin::{ErrorKind, Runtime as _};
use daffy_core::tools::ToolUser;
use serde_json::json;

fn sandbox() -> Sandbox {
    let program = env!("CARGO_BIN_EXE_agentd").into();
    Sandbox::new(Launch::Process { user: ToolUser::Agentd, program })
}

#[test]
fn a_child_process_runs_a_plugin_to_the_same_output_twice() {
    let input = json!({"v": 1, "point": "pre_step", "now": "2026-01-01T00:00:00Z"});
    let source = "console.log(new Date().getTimezoneOffset());\n\
                  return { verdict: 'allow', r: Math.random(), now: Date.now() };";
    let run = || sandbox().run(source, &input, Duration::from_secs(30), 64 << 20);
    let (a, b) = (run(), run());
    assert_eq!(a.output.as_ref().unwrap()["now"], json!(1_767_225_600_000_i64));
    assert_eq!(a.output, b.output);
    assert_eq!((a.run.logs.as_str(), a.run.runtime.as_str()), ("out: 0", RUNTIME));
}

#[test]
fn a_loop_in_a_child_process_ends_at_its_timeout() {
    let started = Instant::now();
    let ran = sandbox().run("while (true) {}", &json!({}), Duration::from_secs(1), 64 << 20);
    assert_eq!(ran.output.unwrap_err().kind, ErrorKind::Timeout);
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
}
