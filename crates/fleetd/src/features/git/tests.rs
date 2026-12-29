//! `/v1/git` through fleetd's real port against the App's fake GitHub, and
//! the `git_*` ops through the real socket (`fleetd/github-app.md`,
//! "Tests"). The NixOS test `nix/tests/github-app.nix` runs real git.

use std::fmt::Write as _;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes};
use daffy_core::FakeClock;
use daffy_core::fleet::git::RefUpdate;
use daffy_core::fleet::{FleetDb, SOURCE_VM};
use daffy_core::relay::CONNECTIONS;
use futures_core::Stream;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use crate::github_app::tests::{TEST_KEY, fake, fake_github};
use crate::github_app::{Config, FAIL_TTL, perms};
use crate::tests::socket::ask;
use crate::{Feature, Fleetd, features};

const FEATURES: &[Feature] = &[
    features::base::FEATURE,
    features::definitions::FEATURE,
    features::github::FEATURE,
    features::git::FEATURE,
];

const ZERO: &str = "0000000000000000000000000000000000000000";
const A: &str = "0123456789abcdef0123456789abcdef01234567";

struct World {
    _dirs: (TempDir, TempDir),
    fake: Arc<fake::Fake>,
    fleetd: Fleetd,
    http: reqwest::Client,
    clock: Arc<FakeClock>,
}

/// fleetd with the App's key, its git and API on the fake, and agent `pm`.
async fn world() -> World {
    let fake = fake_github();
    let url = fake::serve(fake.clone()).await;
    let (data, creds) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(creds.path().join("github-app.pem"), TEST_KEY).unwrap();
    let clock = Arc::new(FakeClock::default());
    let mut o = crate::tests::options(data.path(), &clock, FEATURES);
    o.settings.github = Some(Config {
        app_id: 6_003_610,
        api_url: url.clone(),
        git_url: url,
        refresh_before: Duration::from_mins(10),
        gateway_permissions: perms(&[("metadata", "read")]),
        mcp_hosts: vec!["api.githubcopilot.com".into()],
        credentials: Some(creds.path().to_owned()),
    });
    let fleetd = crate::start(o).await.unwrap();
    for _ in 0..200 {
        if features::github::app(fleetd.fleet()).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(features::github::app(fleetd.fleet()).is_some(), "the App loads its key");
    let text = "name = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";
    let add = json!({"op": "def_add", "agent": "pm", "text": text}).to_string();
    assert_eq!(ask(fleetd.socket(), &[&add]).await[0]["added"], true);
    World { _dirs: (data, creds), fake, fleetd, http: reqwest::Client::new(), clock }
}

/// One `daffy git` op's answer.
async fn op(w: &World, op: &str, args: Value) -> Value {
    let mut line = args;
    line["op"] = json!(op);
    ask(w.fleetd.socket(), &[&line.to_string()]).await.remove(0)
}

/// `(status, body, headers)` of one git request as agent `pm`.
async fn git(w: &World, method: &str, path: &str, body: Vec<u8>) -> (u16, Vec<u8>, String) {
    git_as(w, "pm", method, path, body).await
}

/// `(status, body, headers)` of one git request from the VM `vm`.
async fn git_as(
    w: &World,
    vm: &str,
    method: &str,
    path: &str,
    body: Vec<u8>,
) -> (u16, Vec<u8>, String) {
    let url = format!("http://{}/v1/git{path}", w.fleetd.agent_addr());
    let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
    let resp = w
        .http
        .request(method, url)
        .header(SOURCE_VM, vm)
        .header("git-protocol", "version=2")
        .header("cookie", "secret=1")
        .body(body)
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let headers = format!("{:?}", resp.headers());
    (status, resp.bytes().await.unwrap().to_vec(), headers)
}

/// A git request whose body the test writes frame by frame, chunked and
/// with no `Content-Length`: a body that is still arriving, or never
/// arrives.
struct Wire(TcpStream);

impl Wire {
    /// A `POST` of `path` as agent `pm`, with nothing of its body yet.
    async fn post(w: &World, path: &str) -> Self {
        let mut wire = Self(TcpStream::connect(w.fleetd.agent_addr()).await.unwrap());
        let head = format!(
            "POST /v1/git{path} HTTP/1.1\r\nHost: fleetd\r\n{SOURCE_VM}: pm\r\n\
             content-type: application/x-git-receive-pack-request\r\n\
             transfer-encoding: chunked\r\nconnection: close\r\n\r\n"
        );
        wire.0.write_all(head.as_bytes()).await.unwrap();
        wire
    }

    /// Sends one frame of the body.
    async fn frame(&mut self, data: &[u8]) {
        let len = format!("{:x}\r\n", data.len());
        self.0.write_all(len.as_bytes()).await.unwrap();
        self.0.write_all(data).await.unwrap();
        self.0.write_all(b"\r\n").await.unwrap();
    }

    /// Ends the body. A request fleetd answered first takes no more
    /// bytes, and that write's error is not the test's.
    async fn finish(&mut self) {
        let _ = self.0.write_all(b"0\r\n\r\n").await;
    }

    /// Reads the answer: its status and the whole text.
    async fn answer(mut self) -> (u16, String) {
        let mut back = Vec::new();
        let read = self.0.read_to_end(&mut back);
        let _ = tokio::time::timeout(Duration::from_secs(10), read).await;
        let answer = String::from_utf8_lossy(&back).into_owned();
        let status = answer.split_whitespace().nth(1).expect("an answer line").parse().unwrap();
        (status, answer)
    }

    /// Ends the body, then reads the answer.
    async fn end(mut self) -> (u16, String) {
        self.finish().await;
        self.answer().await
    }
}

/// The frames of a body a test sends to fleetd: one `send` is one frame,
/// and the body ends when the sender drops.
struct Frames(mpsc::Receiver<std::io::Result<Bytes>>);

impl Stream for Frames {
    type Item = std::io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

const REFS: &str = "/o/r.git/info/refs?service=git-upload-pack";
const PUSH_REFS: &str = "/o/r.git/info/refs?service=git-receive-pack";

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn count(db: &FleetDb, sql: &str) -> i64 {
    db.db().query_row(sql, [], |r| r.get(0)).unwrap()
}

/// The ref updates of a push, up to and including their flush.
fn push_commands() -> Vec<u8> {
    let line = format!("{ZERO} {A} refs/heads/agent/pm/x\0 report-status side-band-64k\n");
    format!("{:04x}{line}0000", line.len() + 4).into_bytes()
}

/// A push of `refs/heads/agent/pm/x` from nothing to `A`.
fn push_body() -> Vec<u8> {
    let mut body = push_commands();
    body.extend_from_slice(b"PACK\0\0\0\x02\0\0\0\0");
    body
}

/// The `git_pushed` payloads, once `n` are written (the row is written off
/// the request's thread when its answer ends).
async fn pushed(w: &World, n: usize) -> Vec<Value> {
    let sql = "SELECT payload FROM fleet_events WHERE kind = 'git_pushed' ORDER BY seq";
    for _ in 0..200 {
        let db = w.fleetd.fleet().reader().unwrap();
        let mut stmt = db.db().prepare(sql).unwrap();
        let rows: Vec<String> =
            stmt.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        if rows.len() >= n {
            return rows.iter().map(|r| serde_json::from_str(r).unwrap()).collect();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no {n} git_pushed rows");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_grant_lets_git_fetch_and_push_and_a_revoke_stops_it() {
    let w = world().await;
    let (status, body, _) = git(&w, "GET", REFS, Vec::new()).await;
    assert_eq!(
        (status, text(&body).as_str()),
        (403, "daffy: pm has no git grant for o/r. On the fleet VM: daffy git grant pm o/r\n")
    );
    assert_eq!(w.fake.minted.load(Ordering::SeqCst), 0, "no grant, no token");
    assert!(w.fake.git.lock().unwrap().is_empty(), "the fake got nothing");

    let granted =
        op(&w, "git_grant", json!({"agent": "pm", "repo": "O/r", "readonly": true})).await;
    assert_eq!(
        (granted["changed"].clone(), granted["access"].clone()),
        (json!(true), json!("read"))
    );
    let (status, body, headers) = git(&w, "GET", REFS, Vec::new()).await;
    assert_eq!((status, body.as_slice()), (200, fake::REFS));
    assert!(!headers.contains("www-authenticate") && !headers.contains("x-github"), "{headers}");
    let mint = w.fake.mints.lock().unwrap()[0].clone();
    assert_eq!(mint["repositories"], json!(["r"]));
    assert_eq!(mint["permissions"], json!({"contents": "read", "metadata": "read"}));
    let (status, body, _) = git(&w, "GET", PUSH_REFS, Vec::new()).await;
    assert_eq!(status, 403, "a read grant cannot push");
    assert!(text(&body).contains("read-only git grant for o/r"), "{}", text(&body));

    op(&w, "git_grant", json!({"agent": "pm", "repo": "o/r"})).await;
    assert_eq!(git(&w, "GET", PUSH_REFS, Vec::new()).await.0, 200);
    let (status, body, _) = git(&w, "POST", "/o/r.git/git-receive-pack", push_body()).await;
    assert_eq!(status, 200, "{}", text(&body));
    assert!(text(&body).contains("ok refs/heads/agent/x"), "{}", text(&body));
    assert_eq!(w.fake.pushed.lock().unwrap()[0], push_body(), "the bytes go on unchanged");
    let rows = pushed(&w, 1).await;
    assert_eq!(rows[0]["refs"], json!([{"ref": "refs/heads/agent/pm/x", "old": ZERO, "new": A}]));
    assert_eq!((rows[0]["repo"].clone(), rows[0]["status"].clone()), (json!("o/r"), json!(200)));
    assert_eq!(w.fake.minted.load(Ordering::SeqCst), 2, "one read token, one write token");

    let revoke = json!({"agent": "pm", "repo": "o/r", "reason": "done"});
    assert_eq!(op(&w, "git_revoke", revoke.clone()).await["changed"], true);
    assert_eq!(op(&w, "git_revoke", revoke).await["changed"], false);
    let (status, body, _) = git(&w, "GET", REFS, Vec::new()).await;
    assert_eq!(status, 403);
    assert!(text(&body).contains("revoked by operator (done)"), "{}", text(&body));

    let all = op(&w, "git_grants", json!({})).await;
    assert_eq!(all["grants"][0]["repo"], "o/r");
    assert_eq!(all["grants"][0]["revoked"]["reason"], "done");
    let db = w.fleetd.fleet().reader().unwrap();
    let actor = "SELECT actor FROM fleet_events WHERE kind = 'git_pushed'";
    assert_eq!(db.db().query_row(actor, [], |r| r.get::<_, String>(0)).unwrap(), "agent:pm");
    let kinds = "SELECT COUNT(*) FROM fleet_events WHERE kind IN ('git_granted', 'git_revoked')";
    assert_eq!(count(&db, kinds), 3);
    let leaked = "SELECT COUNT(*) FROM fleet_events WHERE payload LIKE '%ghs_%'";
    assert_eq!(count(&db, leaked), 0, "no token in fleet_events");
    let seen = w.fake.git.lock().unwrap().clone();
    assert_eq!(seen.len(), 3, "{seen:?}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_mint_is_503_and_a_bad_request_never_reaches_github() {
    let w = world().await;
    op(&w, "git_grant", json!({"agent": "pm", "repo": "o/r"})).await;
    w.fake.fail.store(true, Ordering::SeqCst);
    let (status, body, _) = git(&w, "GET", REFS, Vec::new()).await;
    assert_eq!(status, 503);
    assert!(text(&body).contains("cannot get a GitHub token for o/r"), "{}", text(&body));
    assert!(!text(&body).contains("ghs_") && !text(&body).contains("eyJ"), "{}", text(&body));
    w.fake.fail.store(false, Ordering::SeqCst);
    // The failed mint is remembered for FAIL_TTL: let it elapse so the
    // next request mints again.
    w.clock.advance(FAIL_TTL);
    assert_eq!(git(&w, "GET", REFS, Vec::new()).await.0, 200, "a later good mint ends it");

    for (method, path) in [("GET", "/api/v3/user"), ("GET", "/o/r.git/HEAD"), ("PUT", REFS)] {
        let (status, body, _) = git(&w, method, path, Vec::new()).await;
        assert_eq!((status, text(&body)), (403, super::proxy::REFUSED.to_owned()), "{path}");
    }
    let path = "/o/r.git/git-receive-pack";
    let (status, body, _) = git(&w, "POST", path, b"0000".to_vec()).await;
    assert_eq!(status, 200, "an empty update list: {}", text(&body));
    let (status, body, _) = git(&w, "POST", path, b"0010hello there\n0000".to_vec()).await;
    assert_eq!(status, 400, "{}", text(&body));
    let (status, body, _) = git(&w, "POST", path, b"0100".to_vec()).await;
    assert_eq!(status, 400, "the body ends first: {}", text(&body));
    let line = format!("{ZERO} {A} refs/heads/{}\n", "x".repeat(900));
    let one = format!("{:04x}{line}", line.len() + 4);
    let (status, _, _) = git(&w, "POST", path, one.repeat(66).into_bytes()).await;
    assert_eq!(status, 413, "no flush within 64 KB");
    assert_eq!(w.fake.pushed.lock().unwrap().len(), 1, "only the empty update list reached it");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_grant_needs_the_app_on_the_owner_and_a_known_agent() {
    let w = world().await;
    let e = op(&w, "git_grant", json!({"agent": "pm", "repo": "nobody/r"})).await;
    assert_eq!(e["code"], "invalid", "{e}");
    assert!(e["error"].as_str().unwrap().contains("not installed on nobody"), "{e}");
    assert!(e["hint"].as_str().unwrap().contains("Install App"), "{e}");
    let e = op(&w, "git_grant", json!({"agent": "qa", "repo": "o/r"})).await;
    assert_eq!(e["code"], "not_found", "{e}");
    let e = op(&w, "git_grant", json!({"agent": "pm", "repo": "o/r/x"})).await;
    assert_eq!(e["code"], "invalid", "{e}");
    let e = op(&w, "git_revoke", json!({"agent": "pm", "repo": "o/r"})).await;
    assert_eq!(e["code"], "invalid", "a revoke needs a reason: {e}");
    let e = op(&w, "git_grant", json!({"agent": 1})).await;
    assert_eq!(e["code"], "invalid", "{e}");
    let none = op(&w, "git_grants", json!({"agent": "pm"})).await;
    assert_eq!(none["grants"], json!([]));
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_key_git_gets_503() {
    let data = tempfile::tempdir().unwrap();
    let mut o = crate::tests::options(data.path(), &Arc::default(), FEATURES);
    o.settings.github = None;
    let fleetd = crate::start(o).await.unwrap();
    let def = "name = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";
    let add = json!({"op": "def_add", "agent": "pm", "text": def}).to_string();
    ask(fleetd.socket(), &[&add]).await;
    let grant = json!({"op": "git_grant", "agent": "pm", "repo": "o/r"}).to_string();
    assert_eq!(ask(fleetd.socket(), &[&grant]).await[0]["changed"], true, "no App to ask");
    let url = format!("http://{}/v1/git{REFS}", fleetd.agent_addr());
    let resp = reqwest::Client::new().get(url).header(SOURCE_VM, "pm").send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 503);
    assert_eq!(resp.text().await.unwrap(), super::proxy::NO_KEY);
    fleetd.stop().await;
}

/// Runs `sql` on `fleet.db`.
fn sql(w: &World, stmt: &str) {
    w.fleetd.fleet().write(|db| Ok(db.db().execute_batch(stmt)?)).unwrap();
}

/// A fetch's and a push's status and body.
async fn fetch_and_push(w: &World, vm: &str) -> [(u16, String); 2] {
    let (fetch, body, _) = git_as(w, vm, "GET", REFS, Vec::new()).await;
    let fetched = (fetch, text(&body));
    let (push, body, _) = git_as(w, vm, "POST", "/o/r.git/git-receive-pack", push_body()).await;
    [fetched, (push, text(&body))]
}

#[tokio::test(flavor = "multi_thread")]
async fn the_kill_switch_a_hold_and_an_unknown_agent_stop_git_before_a_mint() {
    let w = world().await;
    op(&w, "git_grant", json!({"agent": "pm", "repo": "o/r"})).await;
    // A grant row for a VM that is not an agent: only the gate refuses it.
    sql(
        &w,
        "INSERT INTO git_grants VALUES ('qa', 'o/r', 'write', 1, 'operator', NULL, NULL, NULL)",
    );

    sql(&w, "UPDATE fleet_state SET kill_switch = 1");
    for (status, body) in fetch_and_push(&w, "pm").await {
        assert_eq!(status, 403, "{body}");
        assert!(body.starts_with("daffy: kill_switch: the fleet kill switch is on"), "{body}");
        assert!(body.contains("daffy fleet unkill"), "{body}");
    }
    sql(&w, "UPDATE fleet_state SET kill_switch = 0");
    sql(&w, "INSERT INTO holds VALUES ('pm', 1, 'r')");
    for (status, body) in fetch_and_push(&w, "pm").await {
        assert_eq!(status, 403, "{body}");
        assert!(body.starts_with("daffy: agent_stopped: the operator holds agent pm"), "{body}");
        assert!(body.contains("daffy fleet release pm"), "{body}");
    }
    for (status, body) in fetch_and_push(&w, "qa").await {
        assert_eq!(status, 404, "{body}");
        assert!(body.contains("not_found"), "{body}");
    }
    assert_eq!(w.fake.minted.load(Ordering::SeqCst), 0, "no refused request mints");
    assert!(w.fake.git.lock().unwrap().is_empty(), "the fake got nothing");
    assert!(w.fake.pushed.lock().unwrap().is_empty(), "no push reached the fake");

    sql(&w, "DELETE FROM holds");
    let [(status, body), push] = fetch_and_push(&w, "pm").await;
    assert_eq!((status, body.as_bytes()), (200, fake::REFS), "{body}");
    assert_eq!(push.0, 200, "{}", push.1);
    assert_eq!(w.fake.pushed.lock().unwrap().len(), 1, "the push reached the fake");
    assert_eq!(pushed(&w, 1).await.len(), 1, "one git_pushed row, for the push that went");
    w.fleetd.stop().await;
}

/// A push whose ref updates never arrive is refused `408` at its
/// deadline, instead of holding a slot with no bound (daffy-0ca177).
#[tokio::test]
async fn a_stalled_prefix_read_is_refused_at_its_deadline() {
    let (tx, rx) = mpsc::channel(2);
    tx.send(Ok(Bytes::from_static(b"00"))).await.unwrap();
    let body = Body::from_stream(Frames(rx));
    let Err((status, why)) = super::proxy::commands(body, Duration::from_millis(50)).await else {
        panic!("a stalled prefix read is refused");
    };
    assert_eq!(status.as_u16(), 408, "{why}");
    assert!(why.contains("did not arrive within"), "{why}");
}

/// A push whose body arrives one byte at a time still has its ref updates
/// parsed, and the bytes read stop at their flush (daffy-0ca177).
#[tokio::test]
async fn a_push_in_one_byte_frames_parses_its_refs() {
    let (tx, rx) = mpsc::channel(256);
    let sender = tokio::spawn(async move {
        for byte in push_body() {
            tx.send(Ok(Bytes::from(vec![byte]))).await.unwrap();
        }
    });
    let body = Body::from_stream(Frames(rx));
    let Ok((refs, prefix, _rest)) = super::proxy::commands(body, Duration::from_secs(5)).await
    else {
        panic!("a push in one-byte frames is read");
    };
    sender.await.unwrap();
    let one = RefUpdate { name: "refs/heads/agent/pm/x".into(), old: ZERO.into(), new: A.into() };
    assert_eq!(refs, [one]);
    assert_eq!(&prefix[..], push_commands().as_slice(), "the prefix is the ref updates");
}

/// A push with no `Content-Length`, its frames arriving a few bytes at a
/// time, still records its refs and reaches GitHub unchanged.
#[tokio::test(flavor = "multi_thread")]
async fn a_chunked_push_still_records_its_refs() {
    let w = world().await;
    op(&w, "git_grant", json!({"agent": "pm", "repo": "o/r"})).await;
    let push = push_body();
    let mut wire = Wire::post(&w, "/o/r.git/git-receive-pack").await;
    for frame in push.chunks(7) {
        wire.frame(frame).await;
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let (status, answer) = wire.end().await;
    assert_eq!(status, 200, "{answer}");
    let rows = pushed(&w, 1).await;
    assert_eq!(rows[0]["refs"], json!([{"ref": "refs/heads/agent/pm/x", "old": ZERO, "new": A}]));
    assert_eq!(w.fake.pushed.lock().unwrap()[0], push_body(), "the bytes go on unchanged");
    w.fleetd.stop().await;
}

/// A request queued for its agent's slot is gated and checked again once
/// it holds one: a grant revoked during the wait refuses it, with no mint
/// and nothing reaching GitHub (daffy-48110e). A slot freed by a cut read
/// lets the queue move.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_queued_for_a_slot_sees_a_revoke() {
    let w = world().await;
    // The queued request's repo, and a write grant per repo for the 32
    // that will hold the slots, so each mints its own repo's token: the
    // fake's count of mints says how many requests hold a slot.
    op(&w, "git_grant", json!({"agent": "pm", "repo": "o/r"})).await;
    let mut grants = String::new();
    for n in 1..=CONNECTIONS {
        let _ = writeln!(
            grants,
            "INSERT INTO git_grants VALUES ('pm', 'o/r{n}', 'write', 1, 'operator', NULL, NULL, \
             NULL);"
        );
    }
    sql(&w, &grants);
    let all = u32::try_from(CONNECTIONS).unwrap();
    let mut held = Vec::new();
    for n in 1..=CONNECTIONS {
        let mut wire = Wire::post(&w, &format!("/o/r{n}.git/git-receive-pack")).await;
        wire.frame(b"00").await;
        held.push(wire);
    }
    for _ in 0..400 {
        if w.fake.minted.load(Ordering::SeqCst) == all {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(w.fake.minted.load(Ordering::SeqCst), all, "every slot is taken");

    let mut queued = Wire::post(&w, "/o/r.git/git-receive-pack").await;
    queued.frame(&push_body()).await;
    queued.finish().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(w.fake.minted.load(Ordering::SeqCst), all, "a queued request does not mint");

    op(&w, "git_revoke", json!({"agent": "pm", "repo": "o/r", "reason": "done"})).await;
    // A client whose body ends in the middle of a pkt-line frees its slot
    // with a `400`.
    let freed = held.pop().unwrap();
    let (status, answer) = freed.end().await;
    assert_eq!(status, 400, "{answer}");

    let (status, answer) = queued.answer().await;
    assert_eq!(status, 403, "{answer}");
    assert!(answer.contains("revoked by operator (done)"), "{answer}");
    assert_eq!(w.fake.minted.load(Ordering::SeqCst), all, "a refused request mints nothing");
    let seen = w.fake.git.lock().unwrap().clone();
    assert!(seen.is_empty(), "the queued push never reached GitHub: {seen:?}");

    for wire in held {
        let (status, answer) = wire.end().await;
        assert_eq!(status, 400, "{answer}");
    }
    w.fleetd.stop().await;
}
