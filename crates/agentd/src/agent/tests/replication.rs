//! `agentd/replication.md`, "Tests": agentd's replication task against a
//! fake fleetd: axum on 127.0.0.1 around a core [`Replica`], as fleetd's
//! replication feature, that can be down or lose its answers.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Json, State as Extract};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use daffy_core::fleet::machines::{
    HDR_BODY_SHA256, HDR_MACHINE, HDR_NONCE, HDR_SIGNATURE, HDR_TIMESTAMP, canonical_string,
    hex_decode, sha256_hex,
};
use daffy_core::log::payloads::{
    AgentResumed, AlertCode, CompactionCompleted, ModelId, PauseBy, Prefix,
};
use daffy_core::log::{EventKind, NewEvent, Row, Store};
use daffy_core::proxy::AGENT;
use daffy_core::replica::{AcceptError, Accepted, After, Push, PushAgent, Replica, State, batch};
use daffy_core::{Clock, FakeClock, Seq, Timestamp};
use ring::signature::{ED25519, UnparsedPublicKey};

use super::{Harness, events, receive};
use crate::agent::Agent;
use crate::machine_auth::{MachineKey, MachineSigner};
use crate::replication::{Answer, Link};
use crate::startup::DB;

/// Short heartbeats: the task wakes often in a test.
const FAST: &str = "replication.heartbeat = \"100ms\"\n";

/// A fleetd with one agent's replica.
struct Fake {
    replica: Mutex<Option<Replica>>,
    path: PathBuf,
    clock: Arc<dyn Clock>,
    /// The VM name the edge would give: the caller.
    caller: String,
    down: AtomicBool,
    /// The next this many accepted pushes with rows lose their answer.
    /// A heartbeat (no rows) never counts: it can land at any time.
    lose: AtomicUsize,
    /// Goes down after the next accepted push with rows.
    down_next: AtomicBool,
    /// The first accepted push with a row whose payload holds this text
    /// loses its answer, and the fake goes down. Other rows pushed first
    /// (a heartbeat, an alert) never take it.
    lose_with: Mutex<Option<String>>,
    /// The seq of the row that took `lose_with`.
    lost: Mutex<Option<Seq>>,
    /// Every request that reached the fake, down or not.
    requests: AtomicUsize,
    /// The `x-daffy-agent` of each request, if any.
    named: Mutex<Vec<Option<String>>>,
}

impl Fake {
    async fn start(h: &Harness, caller: &str) -> (Arc<Self>, String) {
        let fake = Arc::new(Self {
            replica: Mutex::default(),
            path: h.data().join("replica.db"),
            clock: h.clock(),
            caller: caller.to_owned(),
            down: AtomicBool::new(false),
            lose: AtomicUsize::new(0),
            down_next: AtomicBool::new(false),
            lose_with: Mutex::default(),
            lost: Mutex::default(),
            requests: AtomicUsize::new(0),
            named: Mutex::default(),
        });
        let app = Router::new()
            .route("/v1/replica", post(push))
            .route("/v1/replica/state", get(state))
            .with_state(fake.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (fake, format!("http://{addr}"))
    }

    fn replica(&self) -> MutexGuard<'_, Option<Replica>> {
        self.replica.lock().unwrap()
    }

    fn replicated(&self) -> Seq {
        self.replica().as_ref().map_or(Seq(0), |r| r.row().unwrap().replicated_seq)
    }

    fn rows(&self) -> Vec<Row> {
        let mut replica = self.replica();
        replica.as_mut().map_or_else(Vec::new, |r| r.store().rows(Seq(0), u64::MAX).unwrap())
    }

    /// Whether `push` takes `lose_with`; then the fake is down.
    fn take_lose_with(&self, push: &Push) -> bool {
        let mut with = self.lose_with.lock().unwrap();
        let Some(text) = with.as_deref() else { return false };
        let Some(row) = push.events.iter().find(|r| r.payload.contains(text)) else {
            return false;
        };
        *self.lost.lock().unwrap() = Some(row.seq);
        *with = None;
        self.down.store(true, Ordering::SeqCst);
        true
    }

    /// Whether the fake answers at all; counts the request and keeps its
    /// `x-daffy-agent`.
    fn up(&self, headers: &HeaderMap) -> bool {
        self.requests.fetch_add(1, Ordering::SeqCst);
        let named = headers.get(AGENT).and_then(|v| v.to_str().ok()).map(str::to_owned);
        self.named.lock().unwrap().push(named);
        !self.down.load(Ordering::SeqCst)
    }
}

async fn push(
    Extract(fake): Extract<Arc<Fake>>,
    headers: HeaderMap,
    Json(push): Json<Push>,
) -> Response {
    if !fake.up(&headers) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let mut replica = fake.replica();
    if replica.is_none() {
        *replica = Some(Replica::create(&fake.path, push.epoch, fake.clock.clone()).unwrap());
    }
    let Some(replica) = replica.as_mut() else { unreachable!("made above") };
    let accepted = replica.accept(&fake.caller, &push);
    let stored = accepted.is_ok() && !push.events.is_empty();
    if stored && fake.down_next.swap(false, Ordering::SeqCst) {
        fake.down.store(true, Ordering::SeqCst);
    }
    if accepted.is_ok() && fake.take_lose_with(&push) {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    match accepted {
        Ok(_) if stored && fake.lose.load(Ordering::SeqCst) > 0 => {
            fake.lose.fetch_sub(1, Ordering::SeqCst);
            StatusCode::BAD_GATEWAY.into_response()
        }
        Ok(a) => Json(a).into_response(),
        Err(AcceptError::Refused(r)) => (StatusCode::CONFLICT, Json(r)).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

async fn state(Extract(fake): Extract<Arc<Fake>>, headers: HeaderMap) -> Response {
    if !fake.up(&headers) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let replica = fake.replica();
    let state = replica.as_ref().map_or_else(
        || State { epoch: None, replicated_seq: Seq(0), last_hash: Row::none_hash() },
        |r| r.row().unwrap().state(),
    );
    Json(state).into_response()
}

/// Waits, in real time, for at most 20 s.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out: {what}");
}

fn last(agent: &Agent) -> Seq {
    agent.store().last_seq().unwrap()
}

fn rows(agent: &Agent) -> Vec<Row> {
    agent.store().rows(Seq(0), u64::MAX).unwrap()
}

async fn replicated(fake: &Fake, agent: &Agent) {
    until("the replica reaches the agent's last seq", || fake.replicated() == last(agent)).await;
    assert_eq!(fake.rows(), rows(agent));
}

/// The texts of the `alert_raised` events with `code`.
fn alerts(agent: &Agent, code: AlertCode) -> Vec<String> {
    events(agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::AlertRaised(a) if a.code == code => Some(a.text),
            _ => None,
        })
        .collect()
}

fn items(agent: &Agent, n: usize, key: &str) {
    for i in 0..n {
        receive(agent, &format!("{key}{i}"), "hello");
    }
}

async fn with_fake(caller: &str) -> (Harness, Arc<Fake>) {
    with_fake_and(caller, "").await
}

async fn with_fake_and(caller: &str, extra: &str) -> (Harness, Arc<Fake>) {
    let h = Harness::new(&format!("{FAST}{extra}"));
    let (fake, url) = Fake::start(&h, caller).await;
    *h.fleetd.lock().unwrap() = Some(url);
    (h, fake)
}

#[tokio::test(flavor = "multi_thread")]
async fn every_event_reaches_the_replica_with_its_projections() {
    let (h, fake) = with_fake("a").await;
    let agent = h.start(Vec::new());
    items(&agent, 100, "k");
    replicated(&fake, &agent).await;
    let mut replica = fake.replica();
    let replica = replica.as_mut().unwrap().store();
    let steps = |s: &Store| {
        let n: i64 = s.db().query_row("SELECT COUNT(*) FROM steps", [], |r| r.get(0)).unwrap();
        n
    };
    assert_eq!(steps(replica), steps(&agent.store()));
    // Each request names the log's agent (M7).
    let named = fake.named.lock().unwrap();
    assert!(!named.is_empty() && named.iter().all(|n| n.as_deref() == Some("a")), "{named:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fleetd_that_was_down_gets_every_event_once_and_the_lag_is_alerted() {
    let (h, fake) = with_fake("a").await;
    fake.down.store(true, Ordering::SeqCst);
    let agent = h.start(Vec::new());
    items(&agent, 5, "k");
    h.clock.advance(Duration::from_secs(600));
    until("agentd raises replication_lag", || {
        !alerts(&agent, AlertCode::ReplicationLag).is_empty()
    })
    .await;
    let lag = alerts(&agent, AlertCode::ReplicationLag);
    assert!(lag[0].contains("10m behind"), "{lag:?}");
    fake.down.store(false, Ordering::SeqCst);
    replicated(&fake, &agent).await;
    assert_eq!(alerts(&agent, AlertCode::ReplicationLag).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_answers_are_sent_again_and_each_event_is_kept_once() {
    let (h, fake) = with_fake("a").await;
    fake.lose.store(2, Ordering::SeqCst);
    let agent = h.start(Vec::new());
    items(&agent, 5, "k");
    until("both answers are lost", || fake.lose.load(Ordering::SeqCst) == 0).await;
    items(&agent, 3, "j");
    replicated(&fake, &agent).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_on_another_vm_is_rejected_and_sends_nothing_more() {
    let (h, fake) = with_fake("b").await;
    let agent = h.start(Vec::new());
    until("replication_rejected", || !alerts(&agent, AlertCode::ReplicationRejected).is_empty())
        .await;
    let text = &alerts(&agent, AlertCode::ReplicationRejected)[0];
    assert!(text.contains("wrong_agent"), "{text}");
    let sent = fake.requests.load(Ordering::SeqCst);
    items(&agent, 3, "k");
    tokio::time::sleep(Duration::from_millis(400)).await;
    drop(agent);
    // A restart does not send either (invariant 4).
    let again = h.start(Vec::new());
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(fake.requests.load(Ordering::SeqCst), sent);
    assert_eq!(alerts(&again, AlertCode::ReplicationRejected).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_that_differs_is_rejected_at_start() {
    let (h, fake) = with_fake("a").await;
    // Another log of `a`, with other rows at the same seqs.
    let other = h.data().join("other.db");
    let mut store = Store::create(&other, "a", h.clock()).unwrap();
    for _ in 0..2 {
        let e = EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator });
        store.append(NewEvent::new(e)).unwrap();
    }
    let mut replica = Replica::create(&fake.path, 1, h.clock()).unwrap();
    replica.accept("a", &batch(&store, &After::start(), 1 << 20).unwrap()).unwrap();
    *fake.replica() = Some(replica);
    let before = fake.rows();

    let agent = h.start(Vec::new());
    until("replication_rejected", || !alerts(&agent, AlertCode::ReplicationRejected).is_empty())
        .await;
    let text = &alerts(&agent, AlertCode::ReplicationRejected)[0];
    assert!(text.contains("diverged"), "{text}");
    assert_eq!(fake.rows(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_starts_agentd_with_the_new_epoch_and_names_the_lost_seqs() {
    // One row per push: fleetd hears of rows it does not get.
    let (h, fake) = with_fake_and("a", "replication.batch_bytes = 1\n").await;
    let agent = h.start(Vec::new());
    items(&agent, 3, "k");
    replicated(&fake, &agent).await;
    let before = fake.replicated();
    fake.down.store(true, Ordering::SeqCst);
    // One commit: a push that agentd built while fleetd was down and that
    // reaches it late holds all three rows or none, so fleetd hears of each.
    let resumed = || NewEvent::new(EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator }));
    agent.store().append_all(vec![resumed(), resumed(), resumed()]).unwrap();
    let known = last(&agent);
    // fleetd takes one more row, hears of the others, and is gone.
    fake.down_next.store(true, Ordering::SeqCst);
    fake.down.store(false, Ordering::SeqCst);
    until("one more push", || fake.down.load(Ordering::SeqCst)).await;
    let kept = fake.replicated();
    assert!(kept == before.next() && kept < known, "{before:?} {kept:?} {known:?}");
    drop(agent);

    // `daffy restore a`: epoch 2. The old disk is now stale.
    let epoch = fake.replica().as_mut().unwrap().restore().unwrap().epoch;
    assert_eq!(epoch, 2);
    fake.down.store(false, Ordering::SeqCst);
    let old = h.start(Vec::new());
    until("replication_rejected", || !alerts(&old, AlertCode::ReplicationRejected).is_empty())
        .await;
    assert!(alerts(&old, AlertCode::ReplicationRejected)[0].contains("stale_epoch"));
    drop(old);
    assert_eq!(fake.replicated(), kept);

    // `daffy-restore`: the replica's file replaces agent.db.
    let db = h.data().join(DB);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db.display()));
    }
    fake.replica().as_ref().unwrap().restore_file(&db).unwrap();
    let agent = h.start(Vec::new());
    assert_eq!(agent.store().agent().unwrap().epoch, 2);
    let body = events(&agent)
        .into_iter()
        .find_map(|e| match e.kind {
            EventKind::InboxReceived(i) if i.body.contains("restored") => Some(i.body),
            _ => None,
        })
        .unwrap();
    let names = format!("events {} to {} are lost", kept.next().get(), known.get());
    assert!(body.contains(&names) && body.contains("epoch 2"), "{body}");
    replicated(&fake, &agent).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resend_that_races_a_purge_goes_on_from_fleetds_row() {
    // One row per push: the resend does not hold the `events_purged`.
    let (h, fake) = with_fake_and("a", "replication.batch_bytes = 1\n").await;
    let agent = h.start(Vec::new());
    replicated(&fake, &agent).await;
    // fleetd stores the secret's row, loses the answer, and is gone.
    *fake.lose_with.lock().unwrap() = Some("hunter2".into());
    receive(&agent, "k0", "the key is hunter2-secret");
    until("the answer is lost", || fake.down.load(Ordering::SeqCst)).await;
    let secret = fake.lost.lock().unwrap().unwrap();
    // A compaction and a purge of the row fleetd has, before the resend.
    {
        let mut store = agent.store();
        let head = store.last_seq().unwrap().next();
        store.append(compaction(head)).unwrap();
        store.purge("hunter2-secret", "leaked key").unwrap().unwrap();
    }
    assert!(fake.rows().iter().any(|r| r.seq == secret && r.payload.contains("hunter2")));
    fake.down.store(false, Ordering::SeqCst);
    replicated(&fake, &agent).await;
    assert!(fake.rows().iter().all(|r| !r.payload.contains("hunter2")));
    assert_eq!(alerts(&agent, AlertCode::ReplicationRejected), Vec::<String>::new());
}

fn compaction(head: Seq) -> NewEvent {
    NewEvent::new(EventKind::CompactionCompleted(CompactionCompleted {
        started: head,
        new_head: head,
        prefix: Prefix {
            definition: "v1".into(),
            model: ModelId("m".into()),
            upstream: None,
            thinking: None,
            cache_ttl: "1h".into(),
            reasoning: None,
            identity: "a".into(),
            tools: "[]".into(),
            system: None,
            plugin: None,
        },
        state_version: head,
        handoff: "h".into(),
        fork_steps: 0,
        tokens: None,
    }))
}

/// One request the signed replica mock saw.
struct SignedRequest {
    method: String,
    path_and_query: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

#[derive(Clone, Default)]
struct SignedMock {
    seen: Arc<Mutex<Vec<SignedRequest>>>,
}

async fn signed_state(
    Extract(mock): Extract<SignedMock>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    mock.seen.lock().unwrap().push(SignedRequest {
        method: "GET".into(),
        path_and_query: uri.path_and_query().map_or("/", |p| p.as_str()).to_owned(),
        headers,
        body: Vec::new(),
    });
    Json(State { epoch: None, replicated_seq: Seq(0), last_hash: Row::none_hash() })
        .into_response()
}

async fn signed_push(
    Extract(mock): Extract<SignedMock>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    mock.seen.lock().unwrap().push(SignedRequest {
        method: "POST".into(),
        path_and_query: uri.path_and_query().map_or("/", |p| p.as_str()).to_owned(),
        headers,
        body: body.to_vec(),
    });
    Json(Accepted { replicated_seq: Seq(0), last_hash: Row::none_hash() }).into_response()
}

async fn signed_mock() -> (SignedMock, String) {
    let mock = SignedMock::default();
    let app = Router::new()
        .route("/v1/replica", post(signed_push))
        .route("/v1/replica/state", get(signed_state))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (mock, base)
}

fn sample_push() -> Push {
    Push {
        epoch: 1,
        agent: PushAgent { name: "a".into(), created_at: Timestamp(0), parent: None },
        after: After::start(),
        events: Vec::new(),
        blobs: Vec::new(),
        rewrites: Vec::new(),
        agent_seq: Seq(0),
    }
}

fn header(map: &HeaderMap, name: &str) -> String {
    map.get(name).unwrap().to_str().unwrap().to_owned()
}

fn verifies(key: &MachineKey, canonical: &str, signature_hex: &str) -> bool {
    let public = hex_decode(&key.public_key_hex()).unwrap();
    let signature = hex_decode(signature_hex).unwrap();
    UnparsedPublicKey::new(&ED25519, public.as_slice())
        .verify(canonical.as_bytes(), &signature)
        .is_ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_replication_requests_carry_five_verifying_headers() {
    let (mock, base) = signed_mock().await;
    let key = Arc::new(MachineKey::generate().unwrap());
    let signer =
        MachineSigner::new(Arc::clone(&key), "example-machine", Arc::new(FakeClock::default()));
    let link = Link::new(&base).with_signer(Some(signer));
    let state = link.state("a").await.unwrap();
    assert_eq!(state.replicated_seq, Seq(0));
    let push = sample_push();
    let answer = link.push("a", &push).await.unwrap();
    assert!(matches!(answer, Answer::Accepted(_)));
    let seen = mock.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for req in seen.iter() {
        assert_eq!(header(&req.headers, HDR_MACHINE), "example-machine");
        let ts: i64 = header(&req.headers, HDR_TIMESTAMP).parse().unwrap();
        assert_eq!(ts, FakeClock::START.as_millis() / 1000);
        let nonce = header(&req.headers, HDR_NONCE);
        let digest = header(&req.headers, HDR_BODY_SHA256);
        assert_eq!(digest, sha256_hex(&req.body));
        let canonical = canonical_string(
            &req.method,
            &req.path_and_query,
            "example-machine",
            ts,
            &nonce,
            &digest,
        );
        assert!(verifies(&key, &canonical, &header(&req.headers, HDR_SIGNATURE)));
    }
    assert_eq!(
        (seen[0].method.as_str(), seen[0].path_and_query.as_str()),
        ("GET", "/v1/replica/state")
    );
    assert_eq!(
        (seen[1].method.as_str(), seen[1].path_and_query.as_str()),
        ("POST", "/v1/replica")
    );
    assert_eq!(serde_json::from_slice::<Push>(&seen[1].body).unwrap(), push);
}

#[tokio::test(flavor = "multi_thread")]
async fn unsigned_replication_requests_carry_no_machine_headers() {
    let (mock, base) = signed_mock().await;
    let link = Link::new(&base);
    link.state("a").await.unwrap();
    link.push("a", &sample_push()).await.unwrap();
    let seen = mock.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let names = [HDR_MACHINE, HDR_TIMESTAMP, HDR_NONCE, HDR_BODY_SHA256, HDR_SIGNATURE];
    for req in seen.iter() {
        for name in names {
            assert!(req.headers.get(name).is_none(), "{name}");
        }
    }
}
