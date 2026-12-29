//! `fleetd/definitions.md`, "The sync task in agentd", against a fake
//! fleetd that serves `GET /v1/definition` as fleetd does.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use daffy_core::Hash;
use daffy_core::definition;
use daffy_core::fleet::definitions::stamp;
use daffy_core::log::EventKind;
use daffy_core::log::payloads::{AlertCode, AlertRaised};
use serde_json::json;
use tokio::sync::Notify;

use super::{Agent, BASE, Harness, events, settle};
use crate::definition::FILE;

/// The bot user id the fake's `auth.test` gives (it serves Slack too).
const BOT: &str = "UBOT";

/// Short sync settings, so a test runs in seconds.
const FAST: &str = "definition.sync_wait = \"1s\"\ndefinition.retry = \"100ms\"\n\
                    definition.check_every = \"300ms\"\n";

/// A fleetd with the versions of one agent, and the agent's Slack.
#[derive(Clone, Default)]
struct Fake {
    versions: Arc<Mutex<Vec<String>>>,
    saved: Arc<Notify>,
    /// The `after` of each request.
    afters: Arc<Mutex<Vec<u64>>>,
    /// The `GET /v1/inbound` polls (the slack inbound task).
    inbound: Arc<Mutex<u32>>,
}

impl Fake {
    /// Saves `text` (stamped) as the next version and returns it.
    fn save(&self, text: &str) -> String {
        let mut versions = self.versions.lock().unwrap();
        let stamped = stamp(text, versions.len() as u64 + 1);
        versions.push(stamped.clone());
        drop(versions);
        self.saved.notify_waiters();
        stamped
    }

    async fn serve(&self, addr: SocketAddr) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/definition", get(answer))
            .route("/v1/inbound", get(inbound))
            .route(
                "/api/auth.test",
                post(|| async { axum::Json(json!({"ok": true, "user_id": BOT})) }),
            )
            .with_state(self.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        addr
    }
}

async fn answer(State(f): State<Fake>, Query(q): Query<HashMap<String, u64>>) -> Response {
    let (after, wait) = (q["after"], q["wait"]);
    f.afters.lock().unwrap().push(after);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(wait);
    loop {
        let saved = f.saved.notified();
        tokio::pin!(saved);
        saved.as_mut().enable();
        let latest = f.versions.lock().unwrap().last().cloned();
        let n = f.versions.lock().unwrap().len() as u64;
        if let Some(text) = latest.filter(|_| n > after) {
            let sha = Hash::of(text.as_bytes());
            return axum::Json(json!({"version": n, "sha256": sha, "text": text})).into_response();
        }
        if tokio::time::timeout_at(deadline, saved).await.is_err() {
            return StatusCode::NO_CONTENT.into_response();
        }
    }
}

/// An empty inbound queue: 204 after a short wait.
async fn inbound(State(f): State<Fake>) -> StatusCode {
    *f.inbound.lock().unwrap() += 1;
    tokio::time::sleep(Duration::from_millis(200)).await;
    StatusCode::NO_CONTENT
}

fn file(h: &Harness) -> String {
    std::fs::read_to_string(h.data().join(FILE)).unwrap_or_default()
}

/// The `definition_overwritten` alert in the log, if it is there yet: the
/// sync task writes the file back before it raises the alert, so a file that
/// matches does not say the alert is in.
fn overwritten(agent: &Agent) -> Option<AlertRaised> {
    events(agent).into_iter().find_map(|e| match e.kind {
        EventKind::AlertRaised(a) if a.code == AlertCode::DefinitionOverwritten => Some(a),
        _ => None,
    })
}

/// Waits up to 10 s for `f`.
async fn until(what: &str, f: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn local() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_saved_version_reaches_the_file_and_loads_at_the_next_boundary() {
    let fake = Fake::default();
    let addr = fake.serve(local()).await;
    let h = Harness::new(FAST);
    *h.fleetd.lock().unwrap() = Some(format!("http://{addr}/"));
    let mut agent = h.start(Vec::new());
    let text = fake.save(&format!("{BASE}{FAST}role = \"r\"\n"));
    until("the file", || file(&h) == text).await;
    assert_eq!(settle(&mut agent).await, ["load_definition"]);
    let loaded = events(&agent).into_iter().rev().find_map(|e| match e.kind {
        EventKind::DefinitionLoaded(d) => Some(d),
        _ => None,
    });
    let loaded = loaded.unwrap();
    assert_eq!(loaded.text, text);
    assert!(loaded.version.starts_with("v1 (sha256:"), "{}", loaded.version);
    assert_eq!(loaded.version, definition::version(&text));
    // The next request asks for versions after 1.
    until("a request after 1", || fake.afters.lock().unwrap().contains(&1)).await;
    assert_eq!(fake.afters.lock().unwrap()[0], 0);
}

/// daffy-fe3145: an agent with neither `slack` nor `dashboard` polls the
/// inbound queue too: its `procedure` notices come in there. daffy-0b67: a
/// synced version that enables `slack` puts the task to Slack's work (it
/// learns the bot) at the boundary that loads it, with no restart.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_with_no_channel_polls_the_queue_and_a_version_that_enables_slack_uses_it() {
    let fake = Fake::default();
    let addr = fake.serve(local()).await;
    let h = Harness::new(FAST);
    *h.fleetd.lock().unwrap() = Some(format!("http://{addr}"));
    *h.slack.lock().unwrap() = Some(format!("http://{addr}"));
    let mut agent = h.start(Vec::new());
    until("an inbound poll", || *fake.inbound.lock().unwrap() > 0).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(agent.slack.bot(), None, "slack is not enabled yet");
    let slack = "operator.slack = \"U0123\"\nchannels.enabled = [\"cli\", \"slack\"]\n";
    let text = fake.save(&format!("{BASE}{FAST}{slack}"));
    until("the file", || file(&h) == text).await;
    assert_eq!(settle(&mut agent).await, ["load_definition"]);
    until("the bot id", || agent.slack.bot().as_deref() == Some(BOT)).await;
}

/// A synced version that removes `slack` keeps the inbound task: the
/// queue still carries `procedure` notices (daffy-fe3145; it stopped the
/// task before, daffy-8512). daffy-8d74: the adapter reaches Slack at the
/// harness's URL.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_removes_slack_keeps_the_inbound_task() {
    let fake = Fake::default();
    let addr = fake.serve(local()).await;
    let slack = "operator.slack = \"U0123\"\nchannels.enabled = [\"cli\", \"slack\"]\n";
    let h = Harness::new(&format!("{FAST}{slack}"));
    *h.fleetd.lock().unwrap() = Some(format!("http://{addr}"));
    *h.slack.lock().unwrap() = Some(format!("http://{addr}"));
    let mut agent = h.start(Vec::new());
    let polls = || *fake.inbound.lock().unwrap();
    until("an inbound poll", || polls() > 0).await;
    until("the bot id", || agent.slack.bot().as_deref() == Some(BOT)).await;
    let text = fake.save(&format!("{BASE}{FAST}"));
    until("the file", || file(&h) == text).await;
    assert_eq!(settle(&mut agent).await, ["load_definition"]);
    let loaded = polls();
    until("a poll after the boundary", || polls() > loaded + 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hand_edit_is_overwritten_with_an_alert() {
    let fake = Fake::default();
    let addr = fake.serve(local()).await;
    let h = Harness::new(FAST);
    *h.fleetd.lock().unwrap() = Some(format!("http://{addr}"));
    let agent = h.start(Vec::new());
    let text = fake.save(&format!("{BASE}{FAST}"));
    until("the file", || file(&h) == text).await;
    std::fs::write(h.data().join(FILE), format!("{text}role = \"mine\"\n")).unwrap();
    until("the file again", || file(&h) == text).await;
    // The file is back before the alert is in the log: wait for the alert.
    until("the definition_overwritten alert", || overwritten(&agent).is_some()).await;
    let alert = overwritten(&agent).unwrap_or_else(|| panic!("no definition_overwritten"));
    assert!(alert.text.contains(&definition::version(&text)), "{}", alert.text);
    until("the stderr line", || {
        h.lines().iter().any(|l| l.starts_with("alert definition_overwritten"))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_fleetd_is_retried_and_the_agent_keeps_its_file() {
    // A port that nothing listens on until the fake starts.
    let addr = SocketAddr::from(([127, 0, 0, 1], daffy_core::testing::unused_port()));
    let h = Harness::new(FAST);
    *h.fleetd.lock().unwrap() = Some(format!("http://{addr}"));
    let _agent = h.start(Vec::new());
    let before = file(&h);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(file(&h), before);
    let down: Vec<String> =
        h.lines().into_iter().filter(|l| l.contains("cannot get the definition")).collect();
    assert_eq!(down.len(), 1, "{down:#?}");
    let fake = Fake::default();
    fake.serve(addr).await;
    let text = fake.save(&format!("{BASE}{FAST}"));
    until("the file", || file(&h) == text).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fleetd_with_an_older_latest_does_not_roll_the_agent_back() {
    let fake = Fake::default();
    let addr = fake.serve(local()).await;
    fake.save(&format!("{BASE}{FAST}"));
    let h = Harness::new(&format!("{FAST}version = 3\n"));
    *h.fleetd.lock().unwrap() = Some(format!("http://{addr}"));
    let before = file(&h);
    let _agent = h.start(Vec::new());
    until("two requests", || fake.afters.lock().unwrap().len() >= 2).await;
    // The first asks for the version in effect too; fleetd has none after 2.
    let afters = fake.afters.lock().unwrap().clone();
    assert_eq!(afters[0], 2);
    assert!(afters[1..].iter().all(|a| *a == 3), "{afters:?}");
    assert_eq!(file(&h), before);
}

/// daffy-0dcd: a file edited while agentd was down keeps its `version`
/// line; fleetd has no newer version, yet the edit is found at start.
#[tokio::test(flavor = "multi_thread")]
async fn a_hand_edit_before_a_restart_is_overwritten_with_an_alert() {
    let fake = Fake::default();
    let addr = fake.serve(local()).await;
    let text = fake.save(&format!("{BASE}{FAST}"));
    let h = Harness::new(FAST);
    std::fs::write(h.data().join(FILE), format!("{text}role = \"mine\"\n")).unwrap();
    *h.fleetd.lock().unwrap() = Some(format!("http://{addr}"));
    let agent = h.start(Vec::new());
    until("the file", || file(&h) == text).await;
    assert_eq!(fake.afters.lock().unwrap()[0], 0);
    until("the alert", || overwritten(&agent).is_some()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_with_fleetds_text_raises_no_alert() {
    let fake = Fake::default();
    let addr = fake.serve(local()).await;
    let text = fake.save(&format!("{BASE}{FAST}"));
    let h = Harness::new(FAST);
    std::fs::write(h.data().join(FILE), &text).unwrap();
    *h.fleetd.lock().unwrap() = Some(format!("http://{addr}"));
    let agent = h.start(Vec::new());
    // The seed answer, then a long-poll after 1 and one check past it.
    until("a request after 1", || fake.afters.lock().unwrap().contains(&1)).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(file(&h), text);
    let alerts = events(&agent).into_iter().filter(|e| {
        matches!(&e.kind, EventKind::AlertRaised(a) if a.code == AlertCode::DefinitionOverwritten)
    });
    assert_eq!(alerts.count(), 0);
}

#[test]
fn the_file_is_0640_whatever_the_umask_or_a_left_temp_file() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    // A temp file a crash left, with the mode UMask=0077 gives.
    let tmp = dir.path().join(format!(".{FILE}.tmp"));
    std::fs::write(&tmp, "old").unwrap();
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).unwrap();
    crate::agent::sync::write(dir.path(), "name = \"a\"\n").unwrap();
    let meta = std::fs::metadata(dir.path().join(FILE)).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o640);
}
