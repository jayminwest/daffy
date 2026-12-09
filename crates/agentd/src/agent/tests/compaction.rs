//! `core/compaction.md` through the loop: the triggers, the fork's steps,
//! deliver blocked during a fork, resume after a kill, and the emergency
//! compaction of the operator.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use daffy_core::compaction::{self, fork_source, prompt};
use daffy_core::context;
use daffy_core::log::payloads::{
    AlertCode, CompactionReason, EffectPolicy, Outcome, PauseBy, StepKind, StepStarted, StopReason,
    Usage,
};
use daffy_core::log::{Event, EventKind, NewEvent, StepLink};
use daffy_core::provider::{CallFuture, Provider, ProviderError, Request, Response};
use daffy_core::{Seq, control};
use serde_json::{Value, json};

use super::{BASE, Harness, calls, done, events, receive, reply, settle};
use crate::agent::{Agent, Tick};
use crate::channels::cli::Control;
use crate::definition::FILE;

/// A provider that gives `script` and keeps every request.
pub(super) struct Recorder {
    script: Mutex<VecDeque<Result<Response, ProviderError>>>,
    requests: Mutex<Vec<Request>>,
}

impl Recorder {
    pub(super) fn new(script: Vec<Result<Response, ProviderError>>) -> Arc<Self> {
        Arc::new(Self { script: Mutex::new(script.into()), requests: Mutex::default() })
    }

    pub(super) fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl Provider for Recorder {
    fn call<'a>(&'a self, req: &'a Request, step_id: Seq, _attempt: u32) -> CallFuture<'a> {
        self.requests.lock().unwrap().push(req.clone());
        let next = self.script.lock().unwrap().pop_front();
        let next = next.unwrap_or_else(|| panic!("no response left for step {step_id}"));
        Box::pin(std::future::ready(next))
    }
}

fn start(h: &Harness, rec: &Arc<Recorder>) -> Agent {
    let p: Arc<dyn Provider> = rec.clone();
    h.try_start(&p).unwrap_or_else(|e| panic!("{e:?}"))
}

/// A final message of a fork.
pub(super) fn handoff(body: &str) -> Result<Response, ProviderError> {
    reply(json!([{"type": "text", "text": body}]), StopReason::EndTurn)
}

/// `calls` whose usage reports `input` tokens.
fn big(input: u64) -> Result<Response, ProviderError> {
    let mut r = calls(&[("t1", "read", json!({"path": "f.txt"}))]);
    if let Ok(r) = r.as_mut() {
        r.usage = Usage { input_tokens: input, ..Usage::default() };
    }
    r
}

async fn tick(agent: &mut Agent) -> &'static str {
    match agent.tick().await.unwrap() {
        Tick::Did(a) => a.name(),
        Tick::Continued => "continued",
        Tick::Wait => "wait",
        Tick::Stopped => "stopped",
        Tick::Ended => "ended",
    }
}

/// The `compaction_started` events: seq and reason.
fn compactions(agent: &Agent) -> Vec<(Seq, CompactionReason)> {
    events(agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::CompactionStarted(s) => Some((e.seq, s.reason)),
            _ => None,
        })
        .collect()
}

fn seq_of(agent: &Agent, kind: &str) -> Vec<Seq> {
    events(agent).into_iter().filter(|e| e.kind.name() == kind).map(|e| e.seq).collect()
}

fn between(agent: &Agent, from: Seq, to: Seq) -> Vec<Event> {
    events(agent).into_iter().filter(|e| e.seq > from && e.seq < to).collect()
}

// spec/milestones.md M2 done-when 2.
#[tokio::test(flavor = "multi_thread")]
async fn a_context_at_the_threshold_compacts_first_and_the_new_context_is_under_it() {
    let h = Harness::new("compaction.compact_at = 4000\ncompaction.keep_tokens = 500\n");
    std::fs::write(h.home().join("f.txt"), "facts\n").unwrap();
    let final_msg = "<archive about=\"2026-10-20\">f.txt holds facts</archive>\
                     <handoff>answer the operator</handoff>";
    let rec = Recorder::new(vec![big(5_000), handoff(final_msg), done()]);
    let mut agent = start(&h, &rec);
    receive(&agent, "k1", "read f.txt");
    assert_eq!(tick(&mut agent).await, "call_model");
    assert_eq!(tick(&mut agent).await, "run_tools");
    let last = {
        let store = agent.store();
        context::build(&store, store.head().unwrap(), agent.now.loaded.def.max_tokens).unwrap()
    };
    assert_eq!(tick(&mut agent).await, "compact", "the compaction runs before the next step");
    receive(&agent, "k2", "during the fork");
    assert_eq!(tick(&mut agent).await, "continue_fork");
    assert_eq!(tick(&mut agent).await, "continue_fork");
    let def = agent.now.loaded.def.clone();
    let head = agent.store().head().unwrap();
    let size = context::size(&agent.store(), head, &def).unwrap();
    assert!(size < def.compaction.compact_at, "{size}");
    assert_eq!(settle(&mut agent).await, ["call_model"]);

    let [(started, CompactionReason::Threshold)] = compactions(&agent)[1..] else {
        panic!("{:?}", compactions(&agent))
    };
    let completed = seq_of(&agent, "compaction_completed").pop().unwrap();
    let during = between(&agent, started, completed);
    assert!(during.iter().all(|e| e.kind.name() != "inbox_delivered"), "deliver waits");
    assert_eq!(during.iter().filter(|e| e.kind.name() == "archive_added").count(), 1);
    let delivered = seq_of(&agent, "inbox_delivered");
    assert!(delivered.last().unwrap() > &completed, "the item goes out after the fork");
    // The fork reads the last context from cache: same model, system, tools,
    // and the earlier messages first.
    let reqs = rec.requests();
    let fork = &reqs[1];
    assert_eq!(
        (&fork.model, &fork.system, fork.tools.get()),
        (&last.model, &last.system, last.tools.get())
    );
    assert_eq!(fork.messages[..last.messages.len()], last.messages[..]);
    assert_eq!(fork.messages.last().unwrap().content[0]["text"], prompt(&def));
    assert!(
        reqs[2].system.handoff().ends_with("answer the operator"),
        "{}",
        reqs[2].system.handoff()
    );
}

// spec/milestones.md M2 done-when 4 (the loop; the quiz half is e2e).
#[tokio::test(flavor = "multi_thread")]
async fn a_model_switch_compacts_with_the_old_model_and_the_next_call_uses_the_new_one() {
    let h = Harness::new("");
    std::fs::write(h.home().join("f.txt"), "facts\n").unwrap();
    let rec =
        Recorder::new(vec![big(10), handoff("<handoff>read f.txt, then reply</handoff>"), done()]);
    let mut agent = start(&h, &rec);
    receive(&agent, "k1", "read f.txt");
    assert_eq!(tick(&mut agent).await, "call_model");
    std::fs::write(h.data().join(FILE), BASE.replace("model = \"m\"", "model = \"m2\"")).unwrap();
    assert_eq!(tick(&mut agent).await, "load_definition");
    assert_eq!(tick(&mut agent).await, "run_tools");
    assert_eq!(tick(&mut agent).await, "compact");
    assert_eq!(settle(&mut agent).await, ["continue_fork", "continue_fork", "call_model"]);
    let [(started, CompactionReason::ModelSwitch)] = compactions(&agent)[1..] else {
        panic!("{:?}", compactions(&agent))
    };
    assert_eq!(agent.store().head().unwrap(), started, "no old-model block in the tail");
    let models: Vec<String> = rec.requests().into_iter().map(|r| r.model).collect();
    assert_eq!(models, ["m", "m", "m2"], "the fork runs on the old model");
    let next = rec.requests().pop().unwrap();
    let envelope = next.messages[0].content[0]["text"].as_str().unwrap().to_owned();
    assert!(envelope.contains("middle of your turn"), "{envelope}");
}

// spec/milestones.md M2 done-when 7 (the control op; the CLI is e2e).
#[tokio::test(flavor = "multi_thread")]
async fn an_emergency_compaction_after_a_rejection_lets_the_next_request_succeed() {
    let h = Harness::new("");
    let rejected = Err(ProviderError::Rejected { status: 400, body: "prompt is too long".into() });
    let rec = Recorder::new(vec![rejected, done()]);
    let mut agent = start(&h, &rec);
    receive(&agent, "k1", "hello");
    assert_eq!(settle(&mut agent).await, ["call_model"]);
    assert!(control::paused(&agent.store()).unwrap().is_some());
    let head = agent.shared().compact(true, "the provider rejects the context").unwrap();
    assert_eq!(agent.store().head().unwrap(), head);
    let (_, c) = context::completed_at(&agent.store(), head).unwrap().unwrap();
    assert!(c.handoff.starts_with("emergency compaction by the operator at "), "{}", c.handoff);
    assert!(c.handoff.contains(": the provider rejects the context. The earlier context is gone."));
    assert!(control::paused(&agent.store()).unwrap().is_some(), "it does not resume");
    agent.shared().resume().unwrap();
    receive(&agent, "k2", "again");
    assert_eq!(settle(&mut agent).await, ["call_model"]);
    let last_model = events(&agent).into_iter().rev().find_map(|e| match e.kind {
        EventKind::StepCompleted(c) => Some(c.outcome),
        _ => None,
    });
    assert_eq!(last_model, Some(Outcome::Ok));
}

// `core/compaction.md`, "Failure behavior": the context reaches max_tokens.
#[tokio::test(flavor = "multi_thread")]
async fn a_context_at_max_tokens_pauses_with_paused_and_an_emergency_compaction_lets_it_go_on() {
    let extra = "compaction.compact_at = 3600\ncompaction.keep_tokens = 1\n\
                 compaction.max_tokens = 4000\n";
    let h = Harness::new(extra);
    std::fs::write(h.home().join("f.txt"), "facts\n").unwrap();
    let rec = Recorder::new(vec![big(5_000), done()]);
    let mut agent = start(&h, &rec);
    receive(&agent, "k1", "read f.txt");
    assert_eq!(settle(&mut agent).await, ["call_model", "run_tools", "pause_full"]);
    assert_eq!(compactions(&agent).len(), 1, "only Init: a fork at max_tokens has no room");
    let paused = control::paused(&agent.store()).unwrap().unwrap();
    assert_eq!(paused.by, PauseBy::Agentd);
    assert!(paused.reason.contains("at compaction.max_tokens (4000)"), "{}", paused.reason);
    let alerts: Vec<_> = events(&agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::AlertRaised(a) => Some(a),
            _ => None,
        })
        .collect();
    let [alert] = &alerts[..] else { panic!("{alerts:?}") };
    assert_eq!(alert.code, AlertCode::Paused);
    assert!(alert.text.contains("daffy compact --emergency"), "{}", alert.text);
    assert!(h.lines().contains(&alert.line()), "{:?}", h.lines());
    // A restart keeps it paused, and raises nothing new.
    drop(agent);
    let mut agent = start(&h, &rec);
    assert_eq!(settle(&mut agent).await, Vec::<&str>::new(), "still paused");
    agent.shared().compact(true, "the context is full").unwrap();
    agent.shared().resume().unwrap();
    receive(&agent, "k2", "go on");
    assert_eq!(settle(&mut agent).await, ["call_model"]);
    assert_eq!(rec.requests().len(), 2, "no request went out at max_tokens");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_operator_compaction_runs_at_the_next_boundary_and_a_fork_cannot_call_bash() {
    let h = Harness::new("");
    let bash = calls(&[("b1", "bash", json!({"command": "echo hi"}))]);
    let rec = Recorder::new(vec![bash, handoff("<handoff>nothing</handoff>")]);
    let mut agent = start(&h, &rec);
    agent.shared().compact(false, "").unwrap();
    assert_eq!(
        settle(&mut agent).await,
        ["compact", "continue_fork", "continue_fork", "continue_fork", "continue_fork"]
    );
    let [(started, CompactionReason::Operator)] = compactions(&agent)[1..] else {
        panic!("{:?}", compactions(&agent))
    };
    let src = fork_source(started);
    let revoked = events(&agent).into_iter().find_map(|e| match e.kind {
        EventKind::StepCompleted(c) if e.source == src && c.outcome != Outcome::Ok => {
            Some(c.outcome)
        }
        _ => None,
    });
    assert_eq!(revoked, Some(Outcome::Revoked));
    assert_eq!(seq_of(&agent, "compaction_completed").len(), 2, "init and this one");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_tail_compacts_when_the_agent_goes_idle() {
    let h = Harness::new("compaction.idle_min_tokens = 5\n");
    let rec = Recorder::new(vec![done(), handoff("<handoff>wait for the operator</handoff>")]);
    let mut agent = start(&h, &rec);
    receive(&agent, "k1", "hello there, a long enough message");
    assert_eq!(
        settle(&mut agent).await,
        ["call_model", "compact", "continue_fork", "continue_fork"]
    );
    assert_eq!(
        compactions(&agent)[1..].iter().map(|c| c.1).collect::<Vec<_>>(),
        [CompactionReason::Idle]
    );
    assert_eq!(tick(&mut agent).await, "wait", "one compaction per idle");
}

/// A final reply whose usage reports `input` tokens.
fn ended(input: u64) -> Result<Response, ProviderError> {
    let mut r = done();
    if let Ok(r) = r.as_mut() {
        r.usage = Usage { input_tokens: input, ..Usage::default() };
    }
    r
}

#[tokio::test(flavor = "multi_thread")]
async fn a_compaction_that_leaves_the_context_over_compact_at_runs_once_then_the_agent_works_on() {
    let h = Harness::new("compaction.compact_at = 3600\ncompaction.keep_tokens = 1\n");
    // The handoff alone is near compact_at: the new context stays over it.
    let fork = handoff(&format!("<handoff>{}</handoff>", "h".repeat(8_000)));
    let rec = Recorder::new(vec![ended(4_100), fork, ended(5_000), ended(5_100)]);
    let mut agent = start(&h, &rec);
    receive(&agent, "k1", "work");
    assert_eq!(
        settle(&mut agent).await,
        ["call_model", "compact", "continue_fork", "continue_fork"]
    );
    let def = agent.now.loaded.def.clone();
    let after = {
        let store = agent.store();
        compaction::after_compaction(&store, store.head().unwrap(), &def).unwrap()
    };
    assert!(after >= def.compaction.compact_at, "{after}");
    // Each later step reports a context over compact_at; none compacts.
    receive(&agent, "k2", "more work");
    assert_eq!(settle(&mut agent).await, ["call_model"]);
    receive(&agent, "k3", "and more");
    assert_eq!(settle(&mut agent).await, ["call_model"]);
    let reasons: Vec<CompactionReason> = compactions(&agent).into_iter().map(|c| c.1).collect();
    assert_eq!(reasons, [CompactionReason::Init, CompactionReason::Threshold]);
    let alerts: Vec<String> = events(&agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::AlertRaised(a) => Some(a.line()),
            _ => None,
        })
        .collect();
    let [alert] = &alerts[..] else { panic!("{alerts:?}") };
    assert!(alert.starts_with("alert compaction_ineffective: "), "{alert}");
    assert!(alert.contains("compaction.compact_at (3600)"), "{alert}");
    assert!(h.lines().contains(alert), "{:?}", h.lines());
    assert!(rec.requests().len() == 4, "every scripted response was used");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_agent_whose_compaction_left_it_at_max_tokens_pauses_and_does_not_fork_again() {
    let extra = "compaction.compact_at = 3600\ncompaction.keep_tokens = 500\n\
                 compaction.max_tokens = 3700\ncompaction.idle_min_tokens = 5\n";
    let h = Harness::new(extra);
    // The handoff alone is over max_tokens; the kept tail is over idle_min_tokens.
    let fork = handoff(&format!("<handoff>{}</handoff>", "h".repeat(8_000)));
    let rec = Recorder::new(vec![ended(3_650), fork]);
    let mut agent = start(&h, &rec);
    receive(&agent, "k1", "work, a message long enough to pass idle_min_tokens");
    assert_eq!(
        settle(&mut agent).await,
        ["call_model", "compact", "continue_fork", "continue_fork", "pause_full"]
    );
    let reasons: Vec<CompactionReason> = compactions(&agent).into_iter().map(|c| c.1).collect();
    assert_eq!(reasons, [CompactionReason::Init, CompactionReason::Threshold], "no Idle fork");
    let codes: Vec<AlertCode> = events(&agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::AlertRaised(a) => Some(a.code),
            _ => None,
        })
        .collect();
    assert_eq!(codes, [AlertCode::CompactionIneffective, AlertCode::Paused]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kill_after_the_final_message_completes_the_compaction_at_restart() {
    let h = Harness::new("");
    let final_msg = "<archive>one</archive><archive about=\"2026-01-02\">two</archive>\
                     <handoff>go on</handoff>";
    {
        let mut agent = start(&h, &Recorder::new(vec![handoff(final_msg)]));
        agent.shared().compact(false, "").unwrap();
        assert_eq!(tick(&mut agent).await, "compact");
        assert_eq!(tick(&mut agent).await, "continue_fork");
    }
    let mut agent = start(&h, &Recorder::new(Vec::new()));
    assert_eq!(settle(&mut agent).await, ["continue_fork"]);
    assert_eq!(seq_of(&agent, "compaction_completed").len(), 2);
    assert_eq!(seq_of(&agent, "archive_added").len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kill_during_the_fork_reruns_its_model_step_with_the_fork_context() {
    let h = Harness::new("");
    let started = {
        let mut agent = start(&h, &Recorder::new(Vec::new()));
        agent.shared().compact(false, "").unwrap();
        assert_eq!(tick(&mut agent).await, "compact");
        let started = compactions(&agent).pop().unwrap().0;
        let step = StepStarted {
            kind: StepKind::Model,
            input: json!({}),
            policy: EffectPolicy::Rerun,
            attempt: 1,
        };
        let e = NewEvent::new(EventKind::StepStarted(step))
            .step(StepLink::This)
            .source(fork_source(started));
        agent.store().append(e).unwrap();
        started
    };
    let rec = Recorder::new(vec![handoff("<handoff>h</handoff>")]);
    let mut agent = start(&h, &rec);
    let reqs = rec.requests();
    assert_eq!(reqs.len(), 1, "recovery reran the fork step");
    let prompt_text = prompt(&agent.now.loaded.def);
    assert_eq!(reqs[0].messages.last().unwrap().content[0]["text"], Value::from(prompt_text));
    assert_eq!(settle(&mut agent).await, ["continue_fork"]);
    let completed: Vec<Seq> =
        seq_of(&agent, "compaction_completed").into_iter().filter(|s| *s > started).collect();
    assert_eq!(completed.len(), 1);
}
