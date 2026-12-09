//! `agentd codemode` as built, over real pipes (`core/codemode.md`,
//! "Process"): a start line, a call answered by the test as agentd would,
//! console lines, then done; a bad line fails the child.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use agentd::codemode::protocol::{
    self, Answer, Call, Done, FromChild, Log, Start, Stream, ToChild,
};
use daffy_core::codemode::CallOutcome;
use serde_json::json;

fn child() -> std::io::Result<std::process::Child> {
    Command::new(env!("CARGO_BIN_EXE_agentd"))
        .arg(agentd::codemode::COMMAND)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
}

#[test]
fn the_child_runs_a_script_over_json_lines() {
    let mut child = child().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let script = "const me = await execute('github.get_me', {});
        console.log('hi', me.login);
        try { await execute('github.delete_repository', {repo: 'x'}); }
        catch (e) { console.error(e.code); }
        return Date.now();";
    let start = Start {
        script: script.into(),
        plugin: None,
        procedure: None,
        seed: protocol::seed("pm/1/7"),
        now_ms: 1_000,
        memory_max: 64 << 20,
        timeout_ms: 10_000,
    };
    protocol::write_line(&mut stdin, &ToChild::Start(start)).unwrap();
    let mut next = || protocol::read_line::<FromChild>(&mut stdout).unwrap().unwrap();
    assert_eq!(
        next(),
        FromChild::Call(Call { n: 1, kind: None, tool: "github.get_me".into(), args: json!({}) })
    );
    let ok = Answer { n: 1, outcome: CallOutcome::Ok, value: json!({"login": "me"}) };
    protocol::write_line(&mut stdin, &ToChild::Result(ok)).unwrap();
    let log = |stream, line: &str| FromChild::Log(Log { stream, line: line.into() });
    assert_eq!(next(), log(Stream::Out, "hi me"));
    let FromChild::Call(call) = next() else { panic!("a call") };
    assert_eq!((call.n, call.tool.as_str()), (2, "github.delete_repository"));
    let refused = Answer {
        n: 2,
        outcome: CallOutcome::NotGranted,
        value: json!("tool github.delete_repository is not granted"),
    };
    protocol::write_line(&mut stdin, &ToChild::Result(refused)).unwrap();
    assert_eq!(next(), log(Stream::Err, "not_granted"));
    assert_eq!(next(), FromChild::Done(Done { value: Some(json!(1_000)), error: None }));
    assert_eq!(protocol::read_line::<FromChild>(&mut stdout), Ok(None), "nothing after done");
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn a_bad_line_fails_the_child() {
    let mut child = child().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"{\"start\":{\"script\":\"await execute('a.b')\",\"seed\":1,\"now_ms\":0,\"memory_max\":67108864,\"timeout_ms\":1000}}\nnot json\n").unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.starts_with("agentd: codemode: bad line: "), "{err}");
    let lines: Vec<String> = out.stdout.lines().map(Result::unwrap).collect();
    assert_eq!(lines, ["{\"call\":{\"n\":1,\"tool\":\"a.b\",\"args\":{}}}"]);
}

/// The `codemode` tool with the child as agentd starts it on a laptop:
/// this binary, `agentd codemode`, as agentd's own user. The timeout counts
/// from the child's spawn, and an instrumented child on a loaded host can
/// take over a second to start: the script that runs has the default timeout,
/// and only the one that loops has a short one.
#[test]
fn the_tool_runs_the_script_in_a_child_process_and_kills_one_past_its_timeout() {
    use std::sync::{Arc, Mutex};

    use agentd::codemode::{Launch, Reach, add_tools};
    use daffy_core::log::payloads::{EffectPolicy, StepKind, StepStarted, ToolCall};
    use daffy_core::log::{EventKind, NewEvent, StepLink, Store};
    use daffy_core::tools::{Ended, PlainFiles, Registry, StepCtx, ToolUser};
    use daffy_core::{Clock, FakeClock, Seq};

    let dir = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let store = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
    let store = Arc::new(Mutex::new(store));
    let program = env!("CARGO_BIN_EXE_agentd").into();
    let reach =
        Reach { gateway: None, launch: Launch::Process { user: ToolUser::Agentd, program } };
    let registry = |codemode: &str| {
        let def = daffy_core::definition::parse(&format!(
            "name = \"pm\"\nrole = \"r\"\nidentity = \"i\"\nmodel = \"m\"\n[provider]\n\
             upstream = \"x\"\n[tools.codemode]\n{codemode}"
        ))
        .unwrap();
        let mut registry = Registry::empty();
        add_tools(&mut registry, &def, &store, &reach).unwrap();
        registry
    };
    let (default, short) = (registry(""), registry("timeout = \"1s\"\n"));
    let run = |registry: &Registry, script: &str| {
        let kind = StepKind::Tool {
            name: "codemode".into(),
            call: ToolCall { model_step: Seq(1), tool_use_id: "toolu_1".into() },
        };
        let started =
            StepStarted { kind, input: json!({}), policy: EffectPolicy::Rerun, attempt: 1 };
        let event = NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This);
        let step_id = store.lock().unwrap().append(event).unwrap();
        let ctx = StepCtx {
            step_id,
            attempt: 1,
            workdir: dir.path(),
            clock: clock.as_ref(),
            files: &PlainFiles,
        };
        registry.get("codemode").unwrap().effect(&json!({"script": script}), &ctx)
    };
    let out = run(&default, "console.log('hi'); return new Date().getTimezoneOffset();").unwrap();
    assert_eq!(out.text, "hi\nreturn: 0");
    let started = std::time::Instant::now();
    let Err(Ended::Failed(e)) = run(&short, "while (true) {}") else { panic!("not Failed") };
    assert_eq!(e.0, "error: timed out after 1s. Calls that ran: none");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}
