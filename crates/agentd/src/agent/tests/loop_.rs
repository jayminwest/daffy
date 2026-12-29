//! `agentd/loop.md`, "Tests".

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use daffy_core::channels::InboxHandle;
use daffy_core::log::payloads::{AlertCode, InboxDelivered, Outcome, PauseBy, StepKind};
use daffy_core::log::{DiskSpace, Event, EventKind, Source};
use daffy_core::provider::{CallFuture, Provider, ProviderError, Request, Response, StopReason};
use daffy_core::step::{Sleep, SleepFuture};
use daffy_core::{Clock, FakeClock, Seq};
use serde_json::json;
use tokio::sync::Notify;

use super::{Harness, calls, done, events, receive, settle};
use crate::agent::{Action, Agent, Tick, next};
use crate::channels::cli::Control;
use crate::definition::TOOLS;
use crate::startup::Options;

/// The `inbox_delivered` events, in order.
fn deliveries(agent: &Agent) -> Vec<InboxDelivered> {
    events(agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::InboxDelivered(d) => Some(d),
            _ => None,
        })
        .collect()
}

/// The kind of each started step: `model` or the tool's name.
fn steps(agent: &Agent) -> Vec<String> {
    events(agent)
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::StepStarted(s) => Some(match &s.kind {
                StepKind::Tool { name, .. } => name.clone(),
                StepKind::Model => "model".to_owned(),
            }),
            _ => None,
        })
        .collect()
}

fn last_kind(agent: &Agent) -> &'static str {
    events(agent).last().map(|e: &Event| e.kind.name()).unwrap()
}

/// `next()` on the agent's log and definition.
fn next_of(agent: &Agent) -> Action {
    next(&agent.store(), &agent.next_now(Some(agent.version()))).unwrap()
}

fn reads(n: usize) -> Result<Response, ProviderError> {
    let list: Vec<(String, serde_json::Value)> =
        (0..n).map(|i| (format!("t{i}"), json!({"path": format!("f{i}.txt")}))).collect();
    let borrowed: Vec<(&str, &str, serde_json::Value)> =
        list.iter().map(|(id, input)| (id.as_str(), "read", input.clone())).collect();
    calls(&borrowed)
}

fn files(h: &Harness, n: usize) {
    for i in 0..n {
        std::fs::write(h.home().join(format!("f{i}.txt")), format!("file {i}\n")).unwrap();
    }
}

/// A provider that blocks each call until released.
pub(super) struct Gate {
    pub entered: Notify,
    pub release: Notify,
    script: Mutex<VecDeque<Result<Response, ProviderError>>>,
}

impl Gate {
    pub fn new(script: Vec<Result<Response, ProviderError>>) -> Arc<Self> {
        Arc::new(Self {
            entered: Notify::new(),
            release: Notify::new(),
            script: Mutex::new(script.into()),
        })
    }
}

impl Provider for Gate {
    fn call<'a>(&'a self, _req: &'a Request, _step_id: Seq, _attempt: u32) -> CallFuture<'a> {
        Box::pin(async move {
            self.entered.notify_one();
            self.release.notified().await;
            self.script.lock().unwrap().pop_front().unwrap()
        })
    }
}

/// A `loop.stop_grace` that never passes.
pub(super) struct Never;

impl Sleep for Never {
    fn sleep(&self, _d: Duration) -> SleepFuture<'_> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn three_tool_calls_left_by_a_kill_run_as_three_tool_steps_then_one_model_step() {
    let h = Harness::new("");
    files(&h, 3);
    let mut agent = h.start(vec![reads(3)]);
    receive(&agent, "k1", "read three files");
    assert!(matches!(agent.tick().await.unwrap(), Tick::Did(Action::CallModel { .. })));
    let before = next_of(&agent);
    drop(agent); // The kill: nothing after the model step ran.
    let mut agent = h.start(vec![super::done()]);
    assert_eq!(next_of(&agent), before, "next() is the same after a restart");
    assert_eq!(settle(&mut agent).await, ["run_tools", "call_model"]);
    assert_eq!(steps(&agent), ["model", "read", "read", "read", "model"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_items_that_arrive_during_a_tool_step_share_one_envelope() {
    let h = Harness::new("");
    files(&h, 1);
    let mut agent = h.start(vec![reads(1), done()]);
    receive(&agent, "k1", "go");
    agent.tick().await.unwrap();
    receive(&agent, "k2", "one");
    receive(&agent, "k3", "two");
    assert_eq!(settle(&mut agent).await, ["run_tools", "call_model"]);
    let d = deliveries(&agent);
    assert_eq!(d.len(), 2);
    assert_eq!(d[1].items.len(), 2);
    assert!(d[1].text.contains("one") && d[1].text.contains("two"), "{}", d[1].text);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_system_item_alone_does_not_wake_and_a_cli_item_joins_it_in_one_envelope() {
    let h = Harness::new("");
    drop(h.start(Vec::new()));
    // The restart's `agentd_started` system item is the only item.
    let mut agent = h.start(vec![done()]);
    assert_eq!(settle(&mut agent).await, Vec::<&str>::new());
    assert_eq!(steps(&agent), Vec::<String>::new());
    receive(&agent, "k1", "hello");
    assert_eq!(settle(&mut agent).await, ["call_model"]);
    assert_eq!(deliveries(&agent)[0].items.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_agent_runs_no_step_and_a_resume_delivers_the_item() {
    let h = Harness::new("");
    let mut agent = h.start(vec![done()]);
    agent.shared().pause("wait").unwrap();
    receive(&agent, "k1", "hello");
    assert_eq!(settle(&mut agent).await, Vec::<&str>::new());
    assert_eq!(steps(&agent), Vec::<String>::new());
    agent.shared().resume().unwrap();
    assert_eq!(settle(&mut agent).await, ["call_model"]);
    assert!(deliveries(&agent)[0].text.contains("hello"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_turn_step_limit_pauses_the_agent_with_an_alert_and_a_restart_keeps_it() {
    let h = Harness::new("[limits]\nturn_steps = 50\n");
    files(&h, 1);
    let mut agent = h.start((0..25).map(|_| reads(1)).collect());
    receive(&agent, "k1", "loop");
    let did = settle(&mut agent).await;
    assert_eq!(did.len(), 51, "{did:?}");
    assert_eq!(did[50], "pause_turn");
    assert_eq!(steps(&agent).len(), 50);
    let paused = daffy_core::control::paused(&agent.store()).unwrap().unwrap();
    assert_eq!(paused.by, PauseBy::Agentd);
    let alert = events(&agent).into_iter().rev().find_map(|e| match e.kind {
        EventKind::AlertRaised(a) => Some(a),
        _ => None,
    });
    assert_eq!(alert.unwrap().code, AlertCode::Paused);
    drop(agent);
    let mut agent = h.start(Vec::new());
    assert_eq!(settle(&mut agent).await, Vec::<&str>::new(), "still paused");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_agent_wakes_at_a_timer_s_fire_time_within_one_second() {
    let h = Harness::bare();
    std::fs::write(
        h.data().join(crate::definition::FILE),
        "name = \"a\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
         tools.enabled = [\"read\", \"set_timer\"]\n",
    )
    .unwrap();
    crate::init::init(h.data(), &h.clock(), &h.env()).unwrap();
    let set = calls(&[("t1", "set_timer", json!({"in": "2m", "reason": "check"}))]);
    let mut agent = h.start(vec![set, done(), done()]);
    receive(&agent, "k1", "remind me");
    assert_eq!(settle(&mut agent).await, ["call_model", "run_tools", "call_model"]);
    let fire = h.clock.now().as_millis() + 120_000;
    for _ in 0..1000 {
        match agent.tick().await.unwrap() {
            Tick::Wait => agent.wait().await.unwrap(),
            Tick::Did(Action::CallModel { .. }) => break,
            other => panic!("{other:?}"),
        }
    }
    let woke = h.clock.now().as_millis();
    assert!(woke >= fire && woke - fire <= 1000, "woke {} ms after the fire time", woke - fire);
    assert!(deliveries(&agent)[1].text.contains("check"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_step_that_ends_with_error_pauses_and_raises_paused() {
    let h = Harness::new("");
    let rejected = Err(ProviderError::from_status(400, None, "bad request"));
    let mut agent = h.start(vec![rejected, done()]);
    receive(&agent, "k1", "hi");
    assert_eq!(settle(&mut agent).await, ["call_model"]);
    let codes: Vec<_> = events(&agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::AlertRaised(a) => Some(a.code),
            _ => None,
        })
        .collect();
    assert_eq!(codes, [AlertCode::Paused]);
    // After the resume the loop calls the model again.
    agent.shared().resume().unwrap();
    assert_eq!(settle(&mut agent).await, ["call_model"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_near_full_disk_raises_disk_low_at_the_first_boundary() {
    let h = Harness::new("");
    let low = |o: &mut Options| o.disk = |_| Ok(DiskSpace { free: 5, total: 100 });
    let mut agent = h.try_start_with(&super::faux(Vec::new()), low).unwrap();
    assert!(matches!(agent.tick().await.unwrap(), Tick::Wait));
    let lows = events(&agent)
        .into_iter()
        .filter(|e| matches!(&e.kind, EventKind::AlertRaised(a) if a.code == AlertCode::DiskLow))
        .count();
    assert_eq!(lows, 1);
    assert!(
        h.lines().iter().any(|l| l.contains("has 5% free. The limit is 10%.")),
        "{:?}",
        h.lines()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn items_and_control_ops_proceed_while_a_model_call_blocks() {
    let h = Harness::new("");
    let gate = Gate::new(vec![done()]);
    let mut agent = h.try_start(&(gate.clone() as Arc<dyn Provider>)).unwrap();
    receive(&agent, "k1", "first");
    let shared = agent.shared().clone();
    let run = tokio::spawn(async move { (agent.tick().await.unwrap(), agent) });
    gate.entered.notified().await;
    let receiver = tokio::task::spawn_blocking(move || {
        shared.receive(super::item("k2", "second")).unwrap();
        shared.pause("busy").unwrap();
    });
    tokio::time::timeout(Duration::from_secs(10), receiver).await.unwrap().unwrap();
    gate.release.notify_one();
    let (tick, agent) = run.await.unwrap();
    assert!(matches!(tick, Tick::Did(Action::CallModel { .. })));
    let completed = events(&agent)
        .iter()
        .any(|e| matches!(&e.kind, EventKind::StepCompleted(c) if c.outcome == Outcome::Ok));
    assert!(completed);
    assert_eq!(deliveries(&agent)[0].items.len(), 1, "the second item waits");
}

#[tokio::test(flavor = "multi_thread")]
async fn sigterm_while_idle_writes_agentd_stopping_last() {
    let h = Harness::new("");
    let never = |o: &mut Options| o.sleep = Arc::new(Never);
    let mut agent = h.try_start_with(&super::faux(Vec::new()), never).unwrap();
    agent.shared().request_stop();
    assert!(matches!(agent.tick().await.unwrap(), Tick::Stopped));
    assert_eq!(last_kind(&agent), "agentd_stopping");
    assert!(!h.exited.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread")]
async fn sigterm_during_a_step_that_ends_in_time_completes_it_then_stops() {
    let h = Harness::new("");
    let gate = Gate::new(vec![done()]);
    let never = |o: &mut Options| o.sleep = Arc::new(Never);
    let mut agent = h.try_start_with(&(gate.clone() as Arc<dyn Provider>), never).unwrap();
    receive(&agent, "k1", "hi");
    let shared = agent.shared().clone();
    let run = tokio::spawn(async move {
        let first = agent.tick().await.unwrap();
        (first, agent.tick().await.unwrap(), agent)
    });
    gate.entered.notified().await;
    shared.request_stop();
    gate.release.notify_one();
    let (first, second, agent) = run.await.unwrap();
    assert!(matches!(first, Tick::Did(Action::CallModel { .. })));
    assert_eq!(second, Tick::Stopped);
    let kinds = super::kinds_after(&agent, 0);
    assert_eq!(kinds[kinds.len() - 2..], ["step_completed", "agentd_stopping"]);
    assert!(!h.exited.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread")]
async fn sigterm_during_a_step_longer_than_stop_grace_stops_and_exits_with_the_step_in_flight() {
    let h = Harness::new("");
    let gate = Gate::new(vec![done()]);
    let mut agent = h.try_start(&(gate.clone() as Arc<dyn Provider>)).unwrap();
    receive(&agent, "k1", "hi");
    let shared = agent.shared().clone();
    let run = tokio::spawn(async move { agent.tick().await.map(|_| agent) });
    gate.entered.notified().await;
    shared.request_stop(); // FakeSleep: the grace passes at once.
    tokio::time::timeout(Duration::from_secs(10), h.exit_called.notified()).await.unwrap();
    assert!(h.exited.load(Ordering::SeqCst), "the grace ended the process");
    let store = Arc::clone(&shared.store);
    let kinds: Vec<_> =
        store.lock().unwrap().read(..).unwrap().iter().map(|e| e.kind.name()).collect();
    assert_eq!(kinds[kinds.len() - 2..], ["step_started", "agentd_stopping"]);
    run.abort();
}

/// An upstream down: 503, which retries with backoff and never pauses (O26).
fn busy() -> Result<Response, ProviderError> {
    Err(ProviderError::from_status(503, None, "busy"))
}

/// A sleeper whose first wait pauses the loop, as `daffy pause` does during
/// an outage, and whose later waits end at once.
struct Pausing {
    clock: Arc<FakeClock>,
    /// The loop's control: the first wait uses it, and pauses.
    control: Mutex<Option<Arc<dyn Control>>>,
    waits: Mutex<Vec<Duration>>,
}

impl Pausing {
    fn new(clock: Arc<FakeClock>) -> Arc<Self> {
        Arc::new(Self { clock, control: Mutex::default(), waits: Mutex::default() })
    }

    /// Pauses the loop at its next wait.
    fn pause_at_next_wait(&self, control: Arc<dyn Control>) {
        *self.control.lock().unwrap() = Some(control);
    }

    /// Every wait so far.
    fn waits(&self) -> Vec<Duration> {
        self.waits.lock().unwrap().clone()
    }
}

impl Sleep for Pausing {
    fn sleep(&self, d: Duration) -> SleepFuture<'_> {
        self.waits.lock().unwrap().push(d);
        self.clock.advance(d);
        let control = self.control.lock().unwrap().take();
        if let Some(control) = control {
            control.pause("upstream down").unwrap();
        }
        Box::pin(std::future::ready(()))
    }
}

/// Each `step_started`'s step and attempt, in order.
fn starts(agent: &Agent) -> Vec<(Seq, u32)> {
    events(agent)
        .into_iter()
        .filter_map(|e| match &e.kind {
            EventKind::StepStarted(s) => e.step_id.map(|id| (id, s.attempt)),
            _ => None,
        })
        .collect()
}

/// Each `step_completed`'s outcome, in order.
fn outcomes(agent: &Agent) -> Vec<Outcome> {
    events(agent)
        .into_iter()
        .filter_map(|e| match &e.kind {
            EventKind::StepCompleted(c) => Some(c.outcome),
            _ => None,
        })
        .collect()
}

/// How many `agent_paused` events there are.
fn pauses(agent: &Agent) -> usize {
    events(agent).iter().filter(|e| matches!(e.kind, EventKind::AgentPaused(_))).count()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_during_an_outage_ends_the_wait_and_the_resume_reruns_the_step() {
    let h = Harness::new("");
    let pausing = Pausing::new(h.clock.clone());
    let script = super::faux(vec![busy(), busy(), done()]);
    let mut agent = h.try_start_with(&script, |o| o.sleep = pausing.clone()).unwrap();
    pausing.pause_at_next_wait(agent.shared().clone());
    receive(&agent, "k1", "hi");
    assert_eq!(settle(&mut agent).await, ["call_model"]);
    // The pause landed in the retry wait: no try started after it, so the
    // step is in flight and the agent is paused.
    assert_eq!(pausing.waits().len(), 1, "the wait ended on the pause");
    assert_eq!(starts(&agent).len(), 1, "no second try after the pause");
    assert_eq!(outcomes(&agent), Vec::<Outcome>::new(), "no step_completed");
    assert_eq!(next_of(&agent), Action::Sleep, "paused");
    // The resume reruns the in-flight step: the same `step_id`, the same
    // attempt (a retry is not a new attempt), and one `step_completed`.
    agent.shared().resume().unwrap();
    assert_eq!(settle(&mut agent).await, ["call_model"]);
    assert_eq!(pausing.waits().len(), 2, "the retry after the resume waited");
    let got = starts(&agent);
    assert_eq!(got.len(), 2, "one step, rerun: {got:?}");
    assert_eq!(got[0], got[1], "same step_id and same attempt");
    assert_eq!(got[0].1, 1, "attempt 1");
    assert_eq!(outcomes(&agent), [Outcome::Ok], "one step_completed");
    assert_eq!(pauses(&agent), 1, "the operator's pause, and none by the step");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_definition_change_during_a_tool_step_loads_after_its_step_completed() {
    let h = Harness::new("");
    let next_def = h.data().join("next.toml");
    let text = std::fs::read_to_string(h.data().join(crate::definition::FILE)).unwrap();
    std::fs::write(&next_def, format!("{text}max_tokens = 2000\n")).unwrap();
    let cmd = format!("cp {} {}", next_def.display(), h.data().join("definition.toml").display());
    let mut agent = h.start(vec![calls(&[("t1", "bash", json!({"command": cmd}))]), done()]);
    receive(&agent, "k1", "change it");
    let did = settle(&mut agent).await;
    assert_eq!(did, ["call_model", "run_tools", "load_definition", "call_model"]);
    let kinds = super::kinds_after(&agent, 0);
    let loaded = kinds.iter().rposition(|k| *k == "definition_loaded").unwrap();
    let completed = kinds.iter().position(|k| *k == "step_completed").unwrap();
    assert!(loaded > completed + 1, "{kinds:?}");
    assert_eq!(agent.now.loaded.def.max_tokens, 2000);
}

#[tokio::test(flavor = "multi_thread")]
async fn twenty_tool_calls_run_as_twenty_steps_in_call_order() {
    let h = Harness::new("[loop]\nmax_parallel = 8\n");
    files(&h, 20);
    let mut agent = h.start(vec![reads(20), done()]);
    receive(&agent, "k1", "read them all");
    assert_eq!(settle(&mut agent).await, ["call_model", "run_tools", "call_model"]);
    let all = events(&agent);
    let mut ids = Vec::new();
    for e in &all {
        if let EventKind::StepCompleted(_) = e.kind {
            let started = all.iter().find(|s| Some(s.seq) == e.step_id).unwrap();
            if let EventKind::StepStarted(s) = &started.kind
                && let StepKind::Tool { call, .. } = &s.kind
            {
                ids.push(call.tool_use_id.clone());
            }
        }
    }
    let want: Vec<String> = (0..20).map(|i| format!("t{i}")).collect();
    assert_eq!(ids, want);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tools_of_this_binary_are_the_tools_agentd_registers() {
    let h = Harness::new("");
    let agent = h.start(Vec::new());
    let mut names = agent.now.registry.names();
    names.sort_unstable();
    assert_eq!(names, TOOLS);
}

/// The `unsent_reply` alerts in the log.
fn unsent(agent: &Agent) -> usize {
    let codes = events(agent).into_iter().filter_map(|e| match e.kind {
        EventKind::AlertRaised(a) => Some(a.code),
        _ => None,
    });
    codes.filter(|c| *c == AlertCode::UnsentReply).count()
}

// core/inbox.md, "System items" (daffy-8f26ea): a cut at max_tokens with
// no tool call wakes the agent, and the second cut in a row ends the turn.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_cut_at_max_tokens_with_no_tool_call_goes_on_and_stops_at_the_cap() {
    let h = Harness::new("");
    let cut = json!([{"type": "text", "text": "half a thought"}]);
    let script = vec![
        super::reply(cut.clone(), StopReason::MaxTokens),
        super::reply(cut, StopReason::MaxTokens),
        done(),
    ];
    let mut agent = h.start(script);
    receive(&agent, "k1", "hi");
    assert_eq!(settle(&mut agent).await, ["call_model", "call_model"]);
    assert_eq!(steps(&agent), ["model", "model"], "the cap ends the turn, not the loop");
    let envelopes = deliveries(&agent);
    assert!(
        envelopes[1].text.contains("stopped at max_tokens"),
        "the second call goes on from the cut item alone: {:?}",
        envelopes[1]
    );
    assert!(h.lines().iter().any(|l| l.starts_with("alert max_tokens_cuts: ")), "{:?}", h.lines());
    assert_eq!(next_of(&agent), Action::GoIdle, "the second cut defers the turn");
}

// core/inbox.md, "Unsent replies" (daffy-9079).
#[tokio::test(flavor = "multi_thread")]
async fn a_dashboard_item_answered_with_text_and_no_send_raises_unsent_reply_once() {
    let h = Harness::new("");
    let text = json!([{"type": "text", "text": "I'm here. What do you need?"}]);
    let mut agent = h.start(vec![super::reply(text, StopReason::EndTurn)]);
    let mut item = super::item("d1", "are you there?");
    item.source = Source::new("dashboard");
    agent.shared().receive(item).unwrap();
    assert_eq!(settle(&mut agent).await, ["call_model"]);
    assert_eq!(unsent(&agent), 1);
    assert!(h.lines().iter().any(|l| l.starts_with("alert unsent_reply: ")), "{:?}", h.lines());
    assert_eq!(next_of(&agent), Action::GoIdle, "its system item defers");
    drop(agent);
    let mut agent = h.start(Vec::new());
    assert_eq!(settle(&mut agent).await, Vec::<&str>::new());
    assert_eq!(unsent(&agent), 1, "a restart does not raise it again");
}

/// Commits of the agent's log from now on.
fn count_commits(agent: &Agent) -> Arc<std::sync::atomic::AtomicUsize> {
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = n.clone();
    agent.shared().write(|s| {
        s.on_commit(Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        }));
    });
    n
}

/// Sets the definition file's mtime `ago` in the past.
fn modified(h: &Harness, ago: Duration) {
    let file = std::fs::File::options().write(true).open(h.data().join(crate::definition::FILE));
    let at = std::time::SystemTime::now().checked_sub(ago).unwrap();
    file.unwrap().set_modified(at).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_tick_with_nothing_new_reads_no_definition_and_commits_nothing() {
    let h = Harness::new("");
    modified(&h, Duration::from_secs(3600));
    let mut agent = h.start(vec![done()]);
    settle(&mut agent).await;
    let (reads, count) = (agent.quiet.reads, events(&agent).len());
    let commits = count_commits(&agent);
    for _ in 0..3 {
        assert_eq!(agent.tick().await.unwrap(), Tick::Wait);
    }
    assert_eq!(agent.quiet.reads, reads, "an idle tick read the definition file");
    assert_eq!(commits.load(Ordering::SeqCst), 0, "an idle tick committed");
    assert_eq!(events(&agent).len(), count);
    receive(&agent, "k1", "hi");
    assert!(settle(&mut agent).await.contains(&"call_model"));
    assert!(commits.load(Ordering::SeqCst) > 0, "the item and the step commit");
    modified(&h, Duration::from_secs(60));
    assert_eq!(agent.tick().await.unwrap(), Tick::Wait);
    assert_eq!(agent.quiet.reads, reads + 1, "a new stamp reads the file again");
}
