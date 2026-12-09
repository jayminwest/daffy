//! The plug-in sandbox (`core/harness.md`, "Tests"): the child on a
//! thread for what the script does, and a fake child process for what
//! agentd does to it.

use std::os::unix::fs::PermissionsExt as _;
use std::time::{Duration, Instant};

use daffy_core::plugin::{ErrorKind, Runtime as _};
use daffy_core::tools::ToolUser;
use serde_json::{Value, json};

use super::*;

const MB: u64 = 1 << 20;

fn input() -> Value {
    json!({"v": 1, "point": "pre_step", "agent": "pm", "now": "2026-01-01T00:00:01Z"})
}

fn run(source: &str) -> Ran {
    run_with(source, Duration::from_secs(5), 64 * MB)
}

fn run_with(source: &str, timeout: Duration, memory_max: u64) -> Ran {
    Sandbox::new(Launch::Thread).run(source, &input(), timeout, memory_max)
}

fn kind(ran: &Ran) -> ErrorKind {
    ran.output.as_ref().expect_err("the run failed").kind
}

#[test]
fn the_clock_and_the_random_numbers_are_functions_of_the_input() {
    let source = "console.log('at', Date.now()); console.error(new Date().toISOString());\n\
                  return { verdict: 'allow', now: Date.now(), r: [Math.random(), Math.random()] };";
    let (a, b) = (run(source), run(source));
    let out = a.output.clone().unwrap();
    assert_eq!(out["now"], json!(1_767_225_601_000_i64));
    assert_eq!(a.output, b.output);
    assert_eq!(a.run.logs, b.run.logs);
    assert_eq!(a.run.logs, "out: at 1767225601000\nerr: 2026-01-01T00:00:01.000Z");
    assert_eq!(a.run.source, plugin::source_hash(source));
    assert_eq!(a.run.runtime, RUNTIME);
    let other = Sandbox::new(Launch::Thread).run(
        source,
        &json!({"now": "2026-01-01T00:00:01Z", "v": 2}),
        Duration::from_secs(5),
        64 * MB,
    );
    assert_ne!(other.output.unwrap()["r"], out["r"], "another input seeds another sequence");
}

#[test]
fn a_plugin_reaches_nothing_outside_its_input() {
    for name in ["execute", "fetch", "require", "ToolError", "setTimeout"] {
        let ran = run(&format!("return {name}('x');"));
        assert_eq!(kind(&ran), ErrorKind::Exception, "{name}");
        let text = &ran.output.unwrap_err().text;
        assert!(text.starts_with("ReferenceError"), "{name}: {text}");
    }
    let ran = run("import fs from 'fs'; return {};");
    assert_eq!(kind(&ran), ErrorKind::Exception);
    assert!(ran.output.unwrap_err().text.contains("SyntaxError"));
}

#[test]
fn a_loop_is_stopped_at_its_timeout() {
    let started = Instant::now();
    let ran = run_with("while (true) {}", Duration::from_millis(300), 64 * MB);
    assert_eq!(kind(&ran), ErrorKind::Timeout);
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
}

#[test]
fn memory_past_the_limit_is_its_own_error() {
    let ran = run_with(
        "const a = []; for (;;) a.push('x'.repeat(1024));",
        Duration::from_secs(10),
        8 * MB,
    );
    assert_eq!(kind(&ran), ErrorKind::Memory, "{:?}", ran.output);
}

#[test]
fn a_promise_an_exception_and_no_return_are_errors() {
    let ran = run("return Promise.resolve({ verdict: 'allow' });");
    assert_eq!(kind(&ran), ErrorKind::BadOutput);
    assert!(ran.output.unwrap_err().text.contains("promise"));
    let ran = run("console.log('before'); throw new Error('no');");
    assert_eq!(ran.output.clone().unwrap_err().to_string(), "exception: Error: no");
    assert_eq!(ran.run.logs, "out: before", "the logs of a failed run are kept");
    assert_eq!(kind(&run("const x = 1;")), ErrorKind::NoReturn);
    assert_eq!(run("return null;").output, Ok(Value::Null));
}

#[test]
fn a_definition_whose_plugin_does_not_compile_names_the_field() {
    let text = "name = \"pm\"\nidentity = \"x\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
                [[hooks.pre_step]]\nname = \"ok\"\njs = 'return { verdict: \"allow\" };'\n\
                [[hooks.pre_step]]\nname = \"broken\"\njs = 'return {'\n";
    let def = daffy_core::definition::parse(text).unwrap();
    let errors = check_definition(&def);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].starts_with("hooks.pre_step[1].js: the JS does not compile: SyntaxError"),
        "{errors:?}"
    );
}

/// A child process that runs `body` as a shell script. It is exec'd
/// directly, not as `/bin/sh <script>`: `Launch::Process` runs
/// `<program> codemode` and takes no other argument.
fn fake(dir: &tempfile::TempDir, body: &str) -> Sandbox {
    let program = dir.path().join("child");
    std::fs::write(&program, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    Sandbox::new(Launch::Process { user: ToolUser::Agentd, program })
}

#[test]
fn a_child_that_hangs_is_killed_at_the_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let ran = fake(&dir, "sleep 30").run("return 1;", &input(), Duration::from_millis(300), MB);
    assert_eq!(kind(&ran), ErrorKind::Timeout);
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
}

#[test]
fn a_child_that_calls_or_ends_with_no_done_line_is_a_runtime_error() {
    let dir = tempfile::tempdir().unwrap();
    let line = r#"echo '{"call":{"n":1,"tool":"a.b","args":{}}}'; sleep 30"#;
    // Each child ends by itself; the long timeout covers a slow first
    // exec of the just-written program on macOS (daffy-724383).
    let ran = fake(&dir, line).run("return 1;", &input(), Duration::from_secs(30), MB);
    assert_eq!(kind(&ran), ErrorKind::Runtime);
    assert!(ran.output.unwrap_err().text.contains("call line"));
    let ran = fake(&dir, "echo broke >&2; exit 3").run(
        "return 1;",
        &input(),
        Duration::from_secs(30),
        MB,
    );
    assert_eq!(
        ran.output.unwrap_err().to_string(),
        "runtime: the child ended with no done line: broke"
    );
}
