//! `fleetd/supervision.md`, "Commands to agentd", against a fake fleetd
//! that serves `GET /v1/control` and `POST /v1/control/ack` as fleetd does:
//! the commands of the `x-daffy-agent` path, or of agent `a` without one.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Json, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use daffy_core::Seq;
use daffy_core::control::paused;
use daffy_core::fleet::supervision::Command;
use daffy_core::log::EventKind;
use daffy_core::log::payloads::{AgentResumed, PauseBy};
use daffy_core::proxy::AGENT;
use serde_json::{Value, json};

use super::subagents::{child, parent, spawn, turn};
use super::{Harness, done, events};
use crate::agent::Agent;
use crate::channels::cli::Control;

const FAST: &str = "definition.sync_wait = \"1s\"\ndefinition.retry = \"100ms\"\n";

/// The commands of each path; an acked one is not sent again.
#[derive(Clone, Default)]
struct Fake {
    commands: Arc<Mutex<Vec<Command>>>,
    acks: Arc<Mutex<Vec<(u64, Seq)>>>,
    /// The `x-daffy-agent` of each ack, if any.
    ackers: Arc<Mutex<Vec<Option<String>>>>,
    /// As a fleetd older than the `agent` field: every command to every
    /// caller, the header ignored.
    old: Arc<Mutex<bool>>,
}

impl Fake {
    fn queue(&self, op: &str, reason: &str) -> u64 {
        self.queue_by(op, "fleetd", reason)
    }

    fn queue_by(&self, op: &str, by: &str, reason: &str) -> u64 {
        self.queue_for(Some("a"), op, by, reason)
    }

    fn queue_for(&self, agent: Option<&str>, op: &str, by: &str, reason: &str) -> u64 {
        let mut c = self.commands.lock().unwrap();
        let id = c.len() as u64 + 1;
        let agent = agent.map(str::to_owned);
        c.push(Command { id, agent, op: op.into(), by: by.into(), reason: reason.into() });
        id
    }

    fn acked(&self) -> Vec<(u64, Seq)> {
        self.acks.lock().unwrap().clone()
    }

    async fn serve(&self) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/control", get(poll))
            .route("/v1/control/ack", post(ack))
            .with_state(self.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        addr
    }
}

/// The request's `x-daffy-agent`, if any.
fn caller(headers: &HeaderMap) -> Option<String> {
    headers.get(AGENT).map(|v| v.to_str().unwrap().to_owned())
}

async fn poll(
    State(f): State<Fake>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, u64>>,
) -> Response {
    let after = q["after"];
    let who = caller(&headers).unwrap_or_else(|| "a".to_owned());
    let old = *f.old.lock().unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(q["wait"]);
    loop {
        let acked: Vec<u64> = f.acked().iter().map(|(id, _)| *id).collect();
        let open: Vec<Command> = f
            .commands
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.id > after && !acked.contains(&c.id))
            .filter(|c| old || c.agent.as_deref() == Some(who.as_str()))
            .cloned()
            .collect();
        if !open.is_empty() {
            return Json(open).into_response();
        }
        if tokio::time::Instant::now() >= deadline {
            return StatusCode::NO_CONTENT.into_response();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn ack(State(f): State<Fake>, headers: HeaderMap, Json(v): Json<Value>) -> Response {
    let id = v["id"].as_u64().unwrap();
    let seq = Seq(v["seq"].as_u64().unwrap());
    f.acks.lock().unwrap().push((id, seq));
    f.ackers.lock().unwrap().push(caller(&headers));
    Json(json!({})).into_response()
}

async fn until(what: &str, f: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_queued_while_agentd_is_down_is_applied_and_acked_at_start() {
    let fake = Fake::default();
    let addr = fake.serve().await;
    let id = fake.queue("pause", "kill switch: runaway");
    let h = Harness::new(FAST);
    *h.fleetd.lock().unwrap() = Some(format!("http://{addr}"));
    let agent = h.start(Vec::new());
    until("the ack", || !fake.acked().is_empty()).await;
    let p = agent.shared().write(|s| paused(s).unwrap()).unwrap();
    assert_eq!((p.by, p.reason.as_str()), (PauseBy::Fleetd, "kill switch: runaway"));
    assert_eq!(fake.acked(), [(id, p.seq)], "acked with the seq of agent_paused");
    // resume clears fleetd's pause.
    let id = fake.queue("resume", "kill switch cleared");
    until("the second ack", || fake.acked().len() == 2).await;
    assert_eq!(agent.shared().write(|s| paused(s).unwrap()), None);
    let last = events(&agent).last().unwrap().seq;
    assert_eq!(fake.acked()[1], (id, last));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fleet_resume_does_not_clear_the_operators_pause() {
    let fake = Fake::default();
    let addr = fake.serve().await;
    let h = Harness::new(FAST);
    *h.fleetd.lock().unwrap() = Some(format!("http://{addr}"));
    let agent = h.start(Vec::new());
    let mine = agent.shared().pause("mine").unwrap();
    fake.queue("pause", "held: x");
    fake.queue("resume", "released");
    until("two acks", || fake.acked().len() == 2).await;
    assert_eq!(fake.acked().iter().map(|(_, s)| *s).collect::<Vec<_>>(), [mine, mine]);
    let p = agent.shared().write(|s| paused(s).unwrap()).unwrap();
    assert_eq!((p.by, p.seq), (PauseBy::Operator, mine));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_operators_commands_act_as_daffy_pause_resume_and_compact() {
    let fake = Fake::default();
    let addr = fake.serve().await;
    let h = Harness::new(FAST);
    *h.fleetd.lock().unwrap() = Some(format!("http://{addr}"));
    let agent = h.start(Vec::new());
    let why = "dashboard:me@example.com: waiting on review";
    fake.queue_by("pause", "operator", why);
    until("the pause", || fake.acked().len() == 1).await;
    let p = agent.shared().write(|s| paused(s).unwrap()).unwrap();
    assert_eq!((p.by, p.reason.as_str(), fake.acked()[0].1), (PauseBy::Operator, why, p.seq));
    // A fleetd resume leaves it; the operator's clears it.
    fake.queue("resume", "kill switch cleared");
    fake.queue_by("resume", "operator", "dashboard:me@example.com");
    until("the resumes", || fake.acked().len() == 3).await;
    assert_eq!(fake.acked()[1].1, p.seq, "fleetd's resume did nothing");
    assert_eq!(agent.shared().write(|s| paused(s).unwrap()), None);
    let last = events(&agent).last().unwrap().clone();
    assert!(matches!(last.kind, EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator })));
    assert_eq!(fake.acked()[2].1, last.seq);
    // compact asks the loop for an Operator compaction; no event yet.
    fake.queue_by("compact", "operator", "dashboard:me@example.com");
    until("the compact", || fake.acked().len() == 4).await;
    assert!(agent.shared().compact_requested());
    assert_eq!(fake.acked()[3].1, last.seq);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_fleetd_is_one_line_and_retried() {
    let addr = SocketAddr::from(([127, 0, 0, 1], daffy_core::testing::unused_port()));
    let h = Harness::new(FAST);
    *h.fleetd.lock().unwrap() = Some(format!("http://{addr}"));
    let _agent = h.start(Vec::new());
    tokio::time::sleep(Duration::from_millis(500)).await;
    let down: Vec<String> =
        h.lines().into_iter().filter(|l| l.contains("cannot get commands")).collect();
    assert_eq!(down.len(), 1, "{down:#?}");
    let fake = Fake::default();
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    let app = Router::new()
        .route("/v1/control", get(poll))
        .route("/v1/control/ack", post(ack))
        .with_state(fake.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    fake.queue("pause", "kill switch: x");
    until("the ack", || fake.acked().len() == 1).await;
}

/// A parent `a` that started subagent `lead`, and the subagent's agentd
/// with `--fleetd` at `fake`: the harness, the parent and the subagent.
async fn lead(fake: &Fake) -> (Harness, Agent, Agent) {
    let h = parent(FAST);
    let def = "identity = \"You lead.\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
               tools.enabled = [\"read\", \"send\"]\nlimits.daily_cost = \"1\"\n";
    let parent = turn(&h, &[("t0", "spawn_subagent", spawn("lead", def))]).await;
    *h.fleetd.lock().unwrap() = Some(format!("http://{}", fake.serve().await));
    let lead = child(&h, vec![done(), done()]);
    (h, parent, lead)
}

// fleetd/supervision.md, "Tests"; core/children.md, "Tests": an operator's
// command to a subagent's path (daffy-acac).
#[tokio::test(flavor = "multi_thread")]
async fn a_subagent_polls_for_its_own_commands_with_its_path() {
    let fake = Fake::default();
    fake.queue("pause", "kill switch: x");
    let (_h, _parent, lead) = lead(&fake).await;
    let why = "operator: check the numbers";
    let id = fake.queue_for(Some("a/lead"), "pause", "operator", why);
    until("the ack", || !fake.acked().is_empty()).await;
    let p = lead.shared().write(|s| paused(s).unwrap()).unwrap();
    assert_eq!((p.by, p.reason.as_str()), (PauseBy::Operator, why));
    assert_eq!(fake.acked(), [(id, p.seq)], "only its own command");
    assert_eq!(*fake.ackers.lock().unwrap(), [Some("a/lead".to_owned())]);
}

// fleetd/supervision.md, "Tests": a fleetd that ignores the header.
#[tokio::test(flavor = "multi_thread")]
async fn a_subagent_takes_no_command_of_another_agent() {
    let fake = Fake::default();
    *fake.old.lock().unwrap() = true;
    fake.queue_for(None, "pause", "fleetd", "held: x");
    let (h, _parent, lead) = lead(&fake).await;
    until("the refusal", || h.lines().iter().any(|l| l.contains("not of a/lead"))).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(fake.acked().is_empty(), "nothing acked");
    assert_eq!(lead.shared().write(|s| paused(s).unwrap()), None);
}
