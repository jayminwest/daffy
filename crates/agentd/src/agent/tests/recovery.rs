//! `agentd/startup.md` step 9 and R14: recovery runs before the inbox
//! opens, every start is a recovery, and a kill at any startup step leaves a
//! log that the next start completes. A kill is an append that a trigger
//! aborts (the start fails there, as a crash would end it), or steps that a
//! test leaves in flight through the writer.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use daffy_core::log::payloads::{
    AgentdStarted, EffectPolicy, Outcome, Response, StepCompleted, StepKind, StepOutput,
    StepStarted, StopReason, ToolCall, Usage,
};
use daffy_core::log::{EventKind, NewEvent, StepLink};
use daffy_core::provider::Provider;
use daffy_core::step::in_flight;
use daffy_core::{Seq, state};
use serde_json::{Value, json};

use super::loop_::Gate;
use super::{Harness, done, events, faux, receive, settle};
use crate::agent::Agent;
use crate::startup::DB;

/// A model step whose response asks for `name` with `input`, and that
/// tool's step, left in flight with `policy`. Returns the tool step's id.
fn in_flight_tool(agent: &Agent, name: &str, input: Value, policy: EffectPolicy) -> Seq {
    let mut store = agent.store();
    let model = StepStarted {
        kind: StepKind::Model,
        input: json!({}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    let model = store.append(NewEvent::new(EventKind::StepStarted(model)).step(StepLink::This));
    let model = model.unwrap();
    let response = Response {
        id: "msg".into(),
        content: json!([{"type": "tool_use", "id": "t1", "name": name, "input": input}]),
        stop_reason: StopReason::ToolUse,
        usage: Usage::default(),
        upstream: None,
    };
    let completed = StepCompleted {
        outcome: Outcome::Ok,
        output: StepOutput::Model(response),
        duration_ms: 0,
        verified: false,
    };
    let completed = NewEvent::new(EventKind::StepCompleted(completed)).step(StepLink::Of(model));
    store.append(completed).unwrap();
    let tool = StepStarted {
        kind: StepKind::Tool {
            name: name.into(),
            call: ToolCall { model_step: model, tool_use_id: "t1".into() },
        },
        input,
        policy,
        attempt: 1,
    };
    store.append(NewEvent::new(EventKind::StepStarted(tool)).step(StepLink::This)).unwrap()
}

/// A model step left in flight (its call never returned).
fn in_flight_model(agent: &Agent) -> Seq {
    let started = StepStarted {
        kind: StepKind::Model,
        input: json!({}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    agent
        .store()
        .append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This))
        .unwrap()
}

/// From now on, an append of `kind` aborts: the start dies there.
fn kill_at(h: &Harness, kind: &str) {
    let db = rusqlite::Connection::open(h.data().join(DB)).unwrap();
    db.execute_batch(&format!(
        "CREATE TRIGGER kill BEFORE INSERT ON events WHEN NEW.kind = '{kind}'
         BEGIN SELECT RAISE(ABORT, 'killed'); END;"
    ))
    .unwrap();
}

fn unkill(h: &Harness) {
    let db = rusqlite::Connection::open(h.data().join(DB)).unwrap();
    db.execute_batch("DROP TRIGGER IF EXISTS kill").unwrap();
}

fn kinds(agent: &Agent) -> Vec<&'static str> {
    super::kinds_after(agent, 0)
}

fn count(agent: &Agent, kind: &str) -> usize {
    kinds(agent).iter().filter(|k| **k == kind).count()
}

/// The index of the last event of `kind`.
fn last(agent: &Agent, kind: &str) -> usize {
    kinds(agent).iter().rposition(|k| *k == kind).unwrap()
}

fn outcome(agent: &Agent, step_id: Seq) -> Outcome {
    events(agent)
        .into_iter()
        .find_map(|e| match e.kind {
            EventKind::StepCompleted(c) if e.step_id == Some(step_id) => Some(c.outcome),
            _ => None,
        })
        .unwrap()
}

fn last_started(agent: &Agent) -> AgentdStarted {
    events(agent)
        .into_iter()
        .rev()
        .find_map(|e| match e.kind {
            EventKind::AgentdStarted(s) => Some(s),
            _ => None,
        })
        .unwrap()
}

/// One control-socket request, one answer line.
fn request(socket: &Path, req: &Value) -> Value {
    let mut s = UnixStream::connect(socket).unwrap();
    s.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
    writeln!(s, "{req}").unwrap();
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_arrives_during_recovery_reaches_the_model_after_agentd_started() {
    let h = Harness::new("");
    let step = {
        let agent = h.start(Vec::new());
        receive(&agent, "k1", "before");
        in_flight_model(&agent)
    };
    // The rerun of the model step blocks until the test lets it go. Meanwhile
    // `daffy status` answers and `daffy send` is received.
    let gate = Gate::new(vec![done(), done()]);
    let socket = h.data().join("agentd.sock");
    let g = gate.clone();
    let client = tokio::spawn(async move {
        g.entered.notified().await;
        let answers = tokio::task::spawn_blocking(move || {
            let status = request(&socket, &json!({"op": "status"}));
            let sent = request(&socket, &json!({"op": "send", "id": "u-1", "text": "during"}));
            (status, sent)
        })
        .await
        .unwrap();
        g.release.notify_one();
        answers
    });
    let mut agent = h.try_start(&(gate.clone() as Arc<dyn Provider>)).unwrap();
    let (status, sent) = client.await.unwrap();
    assert!(status["activity"].is_string(), "{status}");
    assert!(sent["seq"].is_u64(), "{sent}");
    assert_eq!(outcome(&agent, step), Outcome::Ok);
    assert_eq!(last_started(&agent).in_flight, 1);
    let (completed, started) = (last(&agent, "step_completed"), last(&agent, "agentd_started"));
    assert!(completed < started, "{:?}", kinds(&agent));
    assert_eq!(count(&agent, "inbox_delivered"), 0, "nothing is delivered before the loop");
    // The loop delivers both items, after agentd_started.
    let ticks = tokio::spawn(async move { (settle(&mut agent).await, agent) });
    gate.entered.notified().await;
    gate.release.notify_one();
    let (did, agent) = ticks.await.unwrap();
    assert_eq!(did, ["call_model"]);
    assert!(last(&agent, "inbox_delivered") > started);
    let delivered = events(&agent)
        .into_iter()
        .find_map(|e| match e.kind {
            EventKind::InboxDelivered(d) => Some(d.items.len()),
            _ => None,
        })
        .unwrap();
    assert_eq!(delivered, 3, "before, during, and the restart system item");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_agent_with_a_step_in_flight_is_still_paused_after_recovery() {
    use crate::channels::cli::Control;
    let h = Harness::new("");
    std::fs::write(h.home().join("f.txt"), "x\n").unwrap();
    let step = {
        let agent = h.start(Vec::new());
        agent.shared().pause("maintenance").unwrap();
        in_flight_tool(&agent, "read", json!({"path": "f.txt"}), EffectPolicy::Rerun)
    };
    let mut agent = h.start(Vec::new());
    assert_eq!(outcome(&agent, step), Outcome::Ok);
    assert_eq!(in_flight(&agent.store()).unwrap(), Vec::new());
    assert!(daffy_core::control::paused(&agent.store()).unwrap().is_some());
    assert_eq!(settle(&mut agent).await, Vec::<&str>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kill_between_a_state_md_write_and_its_commit_leaves_the_file_and_last_version_agreeing()
{
    let h = Harness::new("");
    let path = h.home().join("state.md");
    let step = {
        let agent = h.start(Vec::new());
        let cmd = "printf '# new\\n' > state.md";
        let step = in_flight_tool(&agent, "bash", json!({"command": cmd}), EffectPolicy::Surface);
        std::fs::write(&path, "# new\n").unwrap(); // the effect ran; the kill came before the commit
        step
    };
    let agent = h.start(Vec::new());
    assert_eq!(outcome(&agent, step), Outcome::Interrupted);
    // R11: startup step 10 sees the change and logs it as a version.
    let file = std::fs::read_to_string(&path).unwrap();
    {
        let store = agent.store();
        let version = state::last(store.db()).unwrap().unwrap();
        assert_eq!(state::text(store.db(), version).unwrap(), file);
    }
    let (changed, started) = (last(&agent, "state_changed"), last(&agent, "agentd_started"));
    assert!(last(&agent, "step_completed") < changed && changed < started, "{:?}", kinds(&agent));
    let s = last_started(&agent);
    assert_eq!((s.in_flight, s.poisoned), (1, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kill_at_each_startup_step_still_reaches_the_loop_with_one_agentd_started() {
    // Steps 1-8 write nothing; 9 (recover), 10 (files) and 13 (started) do.
    for (kind, step) in [
        ("step_completed", "step 9 (recover)"),
        ("state_changed", "step 10 (files)"),
        ("agentd_started", "step 13 (started)"),
    ] {
        // A `Surface` step: its recovery observes no file, so the change
        // to state.md while down is step 10's.
        let h = Harness::new("");
        let tool = {
            let agent = h.start(Vec::new());
            in_flight_tool(&agent, "bash", json!({"command": "true"}), EffectPolicy::Surface)
        };
        std::fs::write(h.home().join("state.md"), "# changed while down\n").unwrap();
        kill_at(&h, kind);
        let err = h.try_start(&faux(Vec::new())).err().unwrap();
        assert!(err.check.contains(step), "{kind}: {err:?}");
        unkill(&h);
        let mut agent = h.start(vec![done()]);
        assert_eq!(count(&agent, "agentd_started"), 2, "{kind}: {:?}", kinds(&agent));
        assert_eq!(outcome(&agent, tool), Outcome::Interrupted);
        assert_eq!(in_flight(&agent.store()).unwrap(), Vec::new());
        assert_eq!(count(&agent, "state_changed"), 2, "{kind}: one init, one external");
        assert_eq!(settle(&mut agent).await, ["call_model"], "{kind}");
        assert!(agent.store().projections_match_rebuild().unwrap());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_projection_schema_change_rebuilds_the_projections_at_startup() {
    let h = Harness::new("");
    std::fs::write(h.home().join("f.txt"), "x\n").unwrap();
    let step = {
        let agent = h.start(Vec::new());
        in_flight_tool(&agent, "read", json!({"path": "f.txt"}), EffectPolicy::Rerun)
    };
    let db = rusqlite::Connection::open(h.data().join(DB)).unwrap();
    db.execute_batch(
        "UPDATE projection_versions SET version = version + 1 WHERE name = 'steps';
         DELETE FROM steps;",
    )
    .unwrap();
    drop(db);
    let agent = h.start(Vec::new());
    // The rebuilt `steps` table showed the step in flight, so recovery ran it.
    assert_eq!(outcome(&agent, step), Outcome::Ok);
    assert!(agent.store().projections_match_rebuild().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sigterm_during_recovery_completes_startup_then_stops_before_any_step_with_exit_0() {
    use nix::sys::signal::{Signal, raise};
    use tokio::signal::unix::{SignalKind, signal};
    let h = Harness::new("");
    let step = {
        let agent = h.start(Vec::new());
        in_flight_model(&agent)
    };
    // Step 9 reruns the model step, and the rerun blocks. A real SIGTERM
    // comes then; the gate opens once this process has seen it.
    let gate = Gate::new(vec![done()]);
    let g = gate.clone();
    let killer = tokio::spawn(async move {
        g.entered.notified().await;
        let mut seen = signal(SignalKind::terminate()).unwrap();
        raise(Signal::SIGTERM).unwrap();
        seen.recv().await;
        g.release.notify_one();
    });
    let never = Arc::new(super::loop_::Never);
    let (code, err) = loop {
        let mut o = h.options(gate.clone());
        o.sleep = never.clone();
        let mut err = Vec::new();
        let run = crate::cli::supervise(o, &mut err);
        let code = tokio::time::timeout(Duration::from_secs(10), run).await;
        let code = code.expect("a stop during startup ran a step: the loop did not stop");
        let err = String::from_utf8(err).unwrap();
        let conflict = code == crate::exit::CONFLICT || err.contains("control socket");
        if !conflict || killer.is_finished() {
            break (code, err);
        }
        std::thread::sleep(Duration::from_millis(5)); // mx-69d57e
    };
    killer.await.unwrap();
    assert_eq!(code, crate::exit::OK, "{err}");
    let db = rusqlite::Connection::open(h.data().join(DB)).unwrap();
    let mut q = db.prepare("SELECT kind, step_id FROM events ORDER BY seq").unwrap();
    let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)));
    let rows: Vec<_> = rows.unwrap().map(Result::unwrap).collect();
    let kinds: Vec<_> = rows.iter().map(|(k, _)| k.as_str()).collect();
    let started = kinds.iter().rposition(|k| *k == "agentd_started").unwrap();
    let id = Some(i64::try_from(step.0).unwrap());
    assert_eq!(rows[started - 1], ("step_completed".to_owned(), id), "{kinds:?}");
    assert_eq!(kinds.last(), Some(&"agentd_stopping"), "{kinds:?}");
    let after = &kinds[started..];
    assert!(!after.iter().any(|k| ["step_started", "inbox_delivered"].contains(k)), "{kinds:?}");
    assert!(!h.exited.load(std::sync::atomic::Ordering::SeqCst), "no stop_grace exit");
}
