//! Backgrounded tools through the loop (`core/step.md`): a background
//! `bash` call over [`FakeUnits`], the job's result as one `tool:<step_id>`
//! item while agentd runs, after a kill, and when the job ended while
//! agentd was down. systemd itself is proven by the NixOS VM tests.

use std::sync::Arc;
use std::time::{Duration, Instant};

use daffy_core::background::{FakeUnits, INTERRUPTED, Watch, unit_name};
use daffy_core::log::EventKind;
use daffy_core::log::payloads::{
    InboxItem, Outcome, OutputBody, StepCompleted, StepOutput, ToolOutput,
};
use daffy_core::{Seq, background};
use serde_json::json;

use super::{Agent, Harness, calls, done, events, faux, receive, settle};
use crate::agent::jobs;
use crate::channels::cli::Control as _;

fn units(h: &Harness) -> Arc<FakeUnits> {
    h.units.clone().unwrap()
}

/// Every `tool` item, with its seq.
fn tool_items(agent: &Agent) -> Vec<(Seq, InboxItem)> {
    events(agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::InboxReceived(i) if i.source.family() == "tool" => Some((e.seq, i)),
            _ => None,
        })
        .collect()
}

/// The step id of the one background start step.
fn start_step(agent: &Agent) -> Seq {
    let running = background::running(&agent.store()).unwrap();
    assert_eq!(running.len(), 1, "{running:?}");
    running[0].step_id
}

/// One watcher poll, as the thread does every second (the harness starts
/// none).
fn poll(h: &Harness, agent: &Agent) {
    let mut watch = Watch::new(h.env().jobs(h.data()).unwrap());
    jobs::poll(agent.shared(), &mut watch, h.clock.as_ref());
}

/// Starts an agent whose model runs `make` in the background, then ends
/// its turn; returns it after the turn, with the job running.
async fn started(h: &Harness, later: usize) -> (Agent, Seq) {
    let mut script =
        vec![calls(&[("t1", "bash", json!({"command": "make", "background": true}))]), done()];
    script.extend((0..later).map(|_| done()));
    let mut agent = h.start(script);
    receive(&agent, "k1", "build it");
    assert_eq!(settle(&mut agent).await, ["call_model", "run_tools", "call_model"]);
    let id = start_step(&agent);
    (agent, id)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_ends_while_agentd_runs_wakes_the_agent_with_one_tool_item() {
    let h = Harness::with_units("");
    let (mut agent, id) = started(&h, 1).await;
    assert_eq!(units(&h).starts(), vec![unit_name(id)]);
    poll(&h, &agent);
    assert_eq!(tool_items(&agent), Vec::new(), "the job still runs");
    units(&h).finish(&unit_name(id), "built", 0).unwrap();
    poll(&h, &agent);
    poll(&h, &agent);
    let items = tool_items(&agent);
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].1.body, "built\nexit 0");
    assert_eq!(settle(&mut agent).await, ["call_model"]);
}

// The harness starts no watcher threads, so a test owns every poll; with
// `watch_every` (agentd: every second) the thread gives the item itself.
#[tokio::test(flavor = "multi_thread")]
async fn the_watcher_thread_gives_an_ended_job_s_item_with_no_poll_of_the_test_s() {
    let h = Harness::with_units("");
    let (agent, id) = started(&h, 0).await;
    drop(agent);
    let every = |o: &mut crate::startup::Options| o.watch_every = Some(Duration::from_millis(10));
    let agent = h.try_start_with(&faux(vec![done()]), every).unwrap();
    units(&h).finish(&unit_name(id), "built", 0).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while tool_items(&agent).is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(tool_items(&agent).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_survives_a_kill_of_agentd_and_its_result_arrives_once() {
    let h = Harness::with_units("");
    let (agent, id) = started(&h, 0).await;
    drop(agent); // The kill.
    let agent = h.start(vec![done()]);
    assert_eq!(tool_items(&agent), Vec::new(), "the job keeps on");
    assert_eq!(units(&h).starts().len(), 1);
    units(&h).finish(&unit_name(id), "built", 0).unwrap();
    poll(&h, &agent);
    assert_eq!(tool_items(&agent).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_ends_while_agentd_is_down_arrives_at_startup() {
    let h = Harness::with_units("");
    let (agent, id) = started(&h, 0).await;
    drop(agent);
    units(&h).finish(&unit_name(id), "built", 1).unwrap();
    let agent = h.start(vec![done()]);
    let items = tool_items(&agent);
    assert_eq!(items.len(), 1, "received in startup step 11");
    assert_eq!(items[0].1.body, "built\nexit 1");
    let started = events(&agent)
        .into_iter()
        .rfind(|e| matches!(e.kind, EventKind::AgentdStarted(_)))
        .unwrap();
    assert!(items[0].0 < started.seq, "before agentd_started");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_gone_with_no_exit_code_after_a_vm_restart_is_interrupted() {
    let h = Harness::with_units("");
    let (agent, id) = started(&h, 0).await;
    drop(agent);
    units(&h).vanish(&unit_name(id));
    let agent = h.start(vec![done()]);
    let items = tool_items(&agent);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].1.body, INTERRUPTED);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_freezes_the_job_until_the_resume() {
    let h = Harness::with_units("");
    let (agent, id) = started(&h, 0).await;
    let mut watch = Watch::new(h.env().jobs(h.data()).unwrap());
    agent.shared().pause("wait").unwrap();
    jobs::poll(agent.shared(), &mut watch, h.clock.as_ref());
    assert!(units(&h).frozen(&unit_name(id)));
    agent.shared().resume().unwrap();
    jobs::poll(agent.shared(), &mut watch, h.clock.as_ref());
    assert!(!units(&h).frozen(&unit_name(id)));
}

#[tokio::test(flavor = "multi_thread")]
async fn agentd_with_no_units_refuses_a_background_call() {
    let h = Harness::new("");
    let mut agent = h.start(vec![
        calls(&[("t1", "bash", json!({"command": "make", "background": true}))]),
        done(),
    ]);
    receive(&agent, "k1", "build it");
    settle(&mut agent).await;
    let refused = events(&agent).into_iter().any(|e| match e.kind {
        EventKind::StepCompleted(StepCompleted {
            outcome: Outcome::Error,
            output: StepOutput::Tool(ToolOutput { body: OutputBody::Text { text }, .. }),
            ..
        }) => text.contains("need systemd"),
        _ => false,
    });
    assert!(refused, "the step is an error that names systemd");
    assert_eq!(background::running(&agent.store()).unwrap(), Vec::new());
}
