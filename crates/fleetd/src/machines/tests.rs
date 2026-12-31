//! `fleetd/self-hosted.md`, "Agent/Pass auth on `:8081`", "One-time
//! enrollment" and "Tests": the Ed25519 helpers, `POST /v1/enroll` and the
//! `:8081` auth middleware, on a real `fleet.db` and a local port.

use std::sync::Arc;

use axum::Router;
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use axum::middleware;
use axum::routing::post;
use daffy_core::fleet::machines::{
    DEFAULT_SKEW_SECONDS, EnrollRequest, MachineKind, MachineRecord, MachineStanding, hex_encode,
    invite_machine, revoke_machine,
};
use daffy_core::fleet::{DB, FleetDb};
use daffy_core::{Clock, FakeClock};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::Settings;

const NOW: i64 = 1_767_225_600;
const JOIN: &str = "pass-join-token";

fn keypair() -> Ed25519KeyPair {
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
}

fn pubkey(kp: &Ed25519KeyPair) -> String {
    hex_encode(kp.public_key().as_ref())
}

fn nonce(n: u8) -> String {
    hex_encode(&[n; 16])
}

fn enroll_request(machine: &str, token: &str, kp: &Ed25519KeyPair) -> EnrollRequest {
    EnrollRequest {
        machine: machine.to_owned(),
        join_token: token.to_owned(),
        public_key: pubkey(kp),
    }
}

fn open_at(dir: &TempDir) -> FleetDb {
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut db = FleetDb::open(&dir.path().join(DB), clock).unwrap();
    db.migrate(&[machines::SCHEMA]).unwrap();
    db
}

fn invite_and_enroll(db: &mut FleetDb, machine: &str, kind: MachineKind, kp: &Ed25519KeyPair) {
    invite_machine(db, machine, kind, JOIN, NOW + 600, NOW).unwrap();
    enroll_machine(db, &enroll_request(machine, JOIN, kp), NOW).unwrap();
}

fn verify(
    db: &mut FleetDb,
    headers: &HeaderMap,
    method: &str,
    path_and_query: &str,
    body: &[u8],
    now: i64,
) -> Result<String, AuthReject> {
    verify_signature_headers(db, headers, method, path_and_query, body, now, DEFAULT_SKEW_SECONDS)
}

fn set(headers: &mut HeaderMap, name: &'static str, value: &str) {
    headers.insert(HeaderName::from_static(name), HeaderValue::from_str(value).unwrap());
}

/// Signs a good request as `agent-a` with nonce `n`, applies `edit` to its
/// headers, and verifies it with `method`, `path_and_query` and `body`.
fn tampered(
    db: &mut FleetDb,
    kp: &Ed25519KeyPair,
    n: u8,
    method: &str,
    path_and_query: &str,
    body: &[u8],
    edit: impl FnOnce(&mut HeaderMap),
) -> Result<String, AuthReject> {
    let h = sign_request(kp, "POST", "/v1/echo?x=1", "agent-a", NOW, &nonce(n), b"payload");
    let mut headers = h.to_header_map();
    edit(&mut headers);
    verify(db, &headers, method, path_and_query, body, NOW)
}

#[test]
fn a_valid_signature_verifies_to_the_machine() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open_at(&dir);
    let kp = keypair();
    invite_and_enroll(&mut db, "agent-a", MachineKind::Agent, &kp);
    let body = b"{\"hello\":1}";
    let h = sign_request(&kp, "POST", "/v1/echo?x=1", "agent-a", NOW, &nonce(1), body);
    let headers = h.to_header_map();
    for name in [HDR_MACHINE, HDR_TIMESTAMP, HDR_NONCE, HDR_BODY_SHA256, HDR_SIGNATURE] {
        assert!(headers.contains_key(name), "{name}");
    }
    assert_eq!(h.body_sha256, sha256_hex(body));
    assert_eq!(h.nonce, nonce(1));
    assert_eq!(h.signature.len(), 128);
    let got = verify(&mut db, &headers, "POST", "/v1/echo?x=1", body, NOW).unwrap();
    assert_eq!(got, "agent-a");
    // `sign_request` signs the method uppercase.
    let h = sign_request(&kp, "post", "/v1/echo?x=1", "agent-a", NOW, &nonce(2), body);
    let got = verify(&mut db, &h.to_header_map(), "POST", "/v1/echo?x=1", body, NOW).unwrap();
    assert_eq!(got, "agent-a");
}

#[track_caller]
fn assert_bad_sig(err: &AuthReject, label: &str) {
    assert!(matches!(err, AuthReject::BadSignature), "{label}: {err}");
}

#[test]
fn a_tampered_request_is_bad_signature() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open_at(&dir);
    let (a, b) = (keypair(), keypair());
    invite_and_enroll(&mut db, "agent-a", MachineKind::Agent, &a);
    invite_and_enroll(&mut db, "agent-b", MachineKind::Agent, &b);
    let body = b"payload";
    // Method, path, query, timestamp, nonce and machine each tampered.
    let err = tampered(&mut db, &a, 1, "PUT", "/v1/echo?x=1", body, |_| {}).unwrap_err();
    assert_bad_sig(&err, "method");
    let err = tampered(&mut db, &a, 2, "POST", "/v1/other?x=1", body, |_| {}).unwrap_err();
    assert_bad_sig(&err, "path");
    let err = tampered(&mut db, &a, 3, "POST", "/v1/echo?x=2", body, |_| {}).unwrap_err();
    assert_bad_sig(&err, "query");
    let err = tampered(&mut db, &a, 4, "POST", "/v1/echo?x=1", body, |h| {
        set(h, HDR_TIMESTAMP, &(NOW + 1).to_string());
    })
    .unwrap_err();
    assert_bad_sig(&err, "timestamp");
    let err = tampered(&mut db, &a, 5, "POST", "/v1/echo?x=1", body, |h| {
        set(h, HDR_NONCE, &nonce(99));
    })
    .unwrap_err();
    assert_bad_sig(&err, "nonce");
    let err = tampered(&mut db, &a, 6, "POST", "/v1/echo?x=1", body, |h| {
        set(h, HDR_MACHINE, "agent-b");
    })
    .unwrap_err();
    assert_bad_sig(&err, "machine");
    assert_eq!((err.status(), err.code()), (401, "bad_signature"));
}

#[test]
fn a_tampered_body_or_hash_is_body_hash_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open_at(&dir);
    let a = keypair();
    invite_and_enroll(&mut db, "agent-a", MachineKind::Agent, &a);
    let body = b"payload";
    // A tampered body, and a tampered body hash header: 401 bad_signature.
    let err = tampered(&mut db, &a, 10, "POST", "/v1/echo?x=1", b"payloae", |_| {}).unwrap_err();
    assert!(matches!(err, AuthReject::BodyHashMismatch), "{err}");
    assert_eq!((err.status(), err.code()), (401, "bad_signature"));
    let err = tampered(&mut db, &a, 11, "POST", "/v1/echo?x=1", body, |h| {
        set(h, HDR_BODY_SHA256, &sha256_hex(b"other"));
    })
    .unwrap_err();
    assert!(matches!(err, AuthReject::BodyHashMismatch), "{err}");
}

#[test]
fn stale_timestamps_are_refused_outside_the_window() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open_at(&dir);
    let kp = keypair();
    invite_and_enroll(&mut db, "agent-a", MachineKind::Agent, &kp);
    let body = b"";
    // 301 s off is outside the 300 s window, with the server's time.
    let h = sign_request(&kp, "GET", "/v1/state", "agent-a", NOW - 301, &nonce(1), body);
    let err = verify(&mut db, &h.to_header_map(), "GET", "/v1/state", body, NOW).unwrap_err();
    assert!(matches!(err, AuthReject::Stale { server_time } if server_time == NOW), "{err}");
    assert_eq!((err.status(), err.code()), (401, "stale"));
    assert!(err.hint().unwrap().contains(&NOW.to_string()));
    // At exactly 300 s it is inside the window and verifies.
    let h = sign_request(&kp, "GET", "/v1/state", "agent-a", NOW - 300, &nonce(2), body);
    let got = verify(&mut db, &h.to_header_map(), "GET", "/v1/state", body, NOW).unwrap();
    assert_eq!(got, "agent-a");
}

#[test]
fn replayed_unknown_and_revoked_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open_at(&dir);
    let kp = keypair();
    invite_and_enroll(&mut db, "agent-a", MachineKind::Agent, &kp);
    let body = b"";
    // Replayed: the same request a second time.
    let h = sign_request(&kp, "GET", "/v1/state", "agent-a", NOW, &nonce(3), body);
    let headers = h.to_header_map();
    let got = verify(&mut db, &headers, "GET", "/v1/state", body, NOW).unwrap();
    assert_eq!(got, "agent-a");
    let err = verify(&mut db, &headers, "GET", "/v1/state", body, NOW).unwrap_err();
    assert!(matches!(err, AuthReject::Replayed), "{err}");
    assert_eq!((err.status(), err.code()), (401, "replayed"));
    // Unknown machine.
    let h = sign_request(&kp, "GET", "/v1/state", "ghost", NOW, &nonce(4), body);
    let err = verify(&mut db, &h.to_header_map(), "GET", "/v1/state", body, NOW).unwrap_err();
    assert!(matches!(err, AuthReject::UnknownMachine), "{err}");
    // Revoked: even a valid signature is 401 revoked.
    assert!(revoke_machine(&mut db, "agent-a", NOW).unwrap());
    let h = sign_request(&kp, "GET", "/v1/state", "agent-a", NOW, &nonce(5), body);
    let err = verify(&mut db, &h.to_header_map(), "GET", "/v1/state", body, NOW).unwrap_err();
    assert!(matches!(err, AuthReject::Revoked), "{err}");
    assert_eq!((err.status(), err.code()), (401, "revoked"));
}

#[test]
fn missing_and_malformed_headers_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open_at(&dir);
    let kp = keypair();
    invite_and_enroll(&mut db, "agent-a", MachineKind::Agent, &kp);
    let body = b"";
    let h = sign_request(&kp, "POST", "/v1/echo", "agent-a", NOW, &nonce(1), body);
    let mut headers = h.to_header_map();
    headers.remove(HDR_MACHINE);
    let err = verify(&mut db, &headers, "POST", "/v1/echo", body, NOW).unwrap_err();
    assert!(matches!(err, AuthReject::MissingHeader(HDR_MACHINE)), "{err}");
    for name in [HDR_TIMESTAMP, HDR_NONCE, HDR_BODY_SHA256, HDR_SIGNATURE] {
        let mut headers = h.to_header_map();
        headers.remove(name);
        let err = verify(&mut db, &headers, "POST", "/v1/echo", body, NOW).unwrap_err();
        assert!(matches!(err, AuthReject::MissingHeader(_)), "{name}: {err}");
    }
    let upper = nonce(0xab).to_uppercase();
    for (name, bad) in [
        (HDR_MACHINE, ""),
        (HDR_TIMESTAMP, "yesterday"),
        (HDR_TIMESTAMP, "-1"),
        (HDR_NONCE, "00"),
        (HDR_NONCE, upper.as_str()),
        (HDR_BODY_SHA256, "00"),
        (HDR_SIGNATURE, "00"),
    ] {
        let mut headers = h.to_header_map();
        set(&mut headers, name, bad);
        let err = verify(&mut db, &headers, "POST", "/v1/echo", body, NOW).unwrap_err();
        assert!(matches!(err, AuthReject::InvalidHeader(_)), "{name}: {err}");
        assert_eq!(err.code(), "invalid_header");
    }
    // A header sent twice is ambiguous.
    let mut headers = h.to_header_map();
    headers.append(HeaderName::from_static(HDR_NONCE), HeaderValue::from_static("00"));
    let err = verify(&mut db, &headers, "POST", "/v1/echo", body, NOW).unwrap_err();
    assert!(matches!(err, AuthReject::InvalidHeader(HDR_NONCE)), "{err}");
}

async fn echo(AuthenticatedMachine(machine): AuthenticatedMachine, body: Bytes) -> Response {
    Json(json!({ "machine": machine, "bytes": body.len() })).into_response()
}

async fn serve(state: MachineAuthState) -> String {
    let signed = Router::new()
        .route("/v1/echo", post(echo))
        .layer(middleware::from_fn_with_state(state.clone(), verify_middleware));
    let app = Router::new().route("/v1/enroll", post(enroll_handler)).merge(signed);
    let app = app.with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

struct World {
    _dir: TempDir,
    fleet: Fleet,
    url: String,
    http: reqwest::Client,
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut db = FleetDb::open(&dir.path().join(DB), Arc::clone(&clock)).unwrap();
    db.migrate(&[machines::SCHEMA]).unwrap();
    let data = dir.path().to_owned();
    let fleet =
        Fleet::new(db, clock, data, Arc::new(Settings::new("https://fleet.example"))).unwrap();
    let state = MachineAuthState {
        fleet: fleet.clone(),
        skew_seconds: DEFAULT_SKEW_SECONDS,
        max_body_bytes: 64,
    };
    let url = serve(state).await;
    World { _dir: dir, fleet, url, http: reqwest::Client::new() }
}

impl World {
    fn invite(&self, machine: &str, kind: MachineKind, token: &str, expires_at: i64) {
        self.fleet
            .write(|db| {
                invite_machine(db, machine, kind, token, expires_at, NOW).unwrap();
                Ok(())
            })
            .unwrap();
    }

    fn revoke(&self, machine: &str) {
        self.fleet.write(|db| revoke_machine(db, machine, NOW)).unwrap();
    }

    fn record(&self, machine: &str) -> Option<MachineRecord> {
        self.fleet.write(|db| get_machine(db, machine)).unwrap()
    }

    async fn enroll(&self, req: &EnrollRequest) -> (u16, Value) {
        let res = self
            .http
            .post(format!("{}/v1/enroll", self.url))
            .header("content-type", "application/json")
            .body(serde_json::to_string(req).unwrap())
            .send()
            .await
            .unwrap();
        reply(res).await
    }

    fn signed_post(
        &self,
        kp: &Ed25519KeyPair,
        machine: &str,
        path_and_query: &str,
        now: i64,
        n: u8,
        body: &[u8],
    ) -> reqwest::RequestBuilder {
        let h = sign_request(kp, "POST", path_and_query, machine, now, &nonce(n), body);
        self.http
            .post(format!("{}{path_and_query}", self.url))
            .headers(h.to_header_map())
            .body(body.to_vec())
    }
}

async fn reply(res: reqwest::Response) -> (u16, Value) {
    let status = res.status().as_u16();
    let bytes = res.bytes().await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn enroll_once_then_already_enrolled() {
    let w = world().await;
    let kp = keypair();
    w.invite("agent-a", MachineKind::Agent, JOIN, NOW + 600);
    let req = enroll_request("agent-a", JOIN, &kp);
    let (status, body) = w.enroll(&req).await;
    assert_eq!(status, 200);
    assert_eq!(body, json!({ "machine": "agent-a", "kind": "agent", "enrolled_at": NOW }));
    let m = w.record("agent-a").unwrap();
    assert_eq!(m.standing, MachineStanding::Enrolled);
    assert_eq!(m.public_key, Some(hex_decode(&pubkey(&kp)).unwrap()));
    assert_eq!(m.consumed_at, Some(NOW));
    assert_eq!(m.join_hash, None);
    // A second enroll is 409 already_enrolled.
    let (status, body) = w.enroll(&req).await;
    assert_eq!(status, 409);
    assert_eq!(body["code"], "already_enrolled");
    // A pass enrolls as `pass`.
    w.invite("fleet-r42-pass1", MachineKind::Pass, JOIN, NOW + 600);
    let pass = enroll_request("fleet-r42-pass1", JOIN, &kp);
    let (status, body) = w.enroll(&pass).await;
    assert_eq!(status, 200);
    assert_eq!(body["kind"], "pass");
}

#[tokio::test]
async fn enroll_refusals_have_their_codes() {
    let w = world().await;
    let kp = keypair();
    // Unknown machine and wrong token: 401 invalid_token.
    let (status, body) = w.enroll(&enroll_request("ghost", JOIN, &kp)).await;
    assert_eq!((status, body["code"].as_str()), (401, Some("invalid_token")));
    w.invite("agent-a", MachineKind::Agent, JOIN, NOW + 600);
    let (status, body) = w.enroll(&enroll_request("agent-a", "wrong", &kp)).await;
    assert_eq!((status, body["code"].as_str()), (401, Some("invalid_token")));
    // A bad public key: 400 invalid_key, with a hint.
    let mut bad = enroll_request("agent-a", JOIN, &kp);
    bad.public_key = "00".into();
    let (status, body) = w.enroll(&bad).await;
    assert_eq!((status, body["code"].as_str()), (400, Some("invalid_key")));
    assert!(body["hint"].is_string());
    // An expired token: 401 expired_token.
    w.invite("agent-b", MachineKind::Agent, JOIN, NOW - 1);
    let (status, body) = w.enroll(&enroll_request("agent-b", JOIN, &kp)).await;
    assert_eq!((status, body["code"].as_str()), (401, Some("expired_token")));
    // Malformed JSON: 400 invalid_request.
    let res = w
        .http
        .post(format!("{}/v1/enroll", w.url))
        .header("content-type", "application/json")
        .body("not json")
        .send()
        .await
        .unwrap();
    let (status, body) = reply(res).await;
    assert_eq!((status, body["code"].as_str()), (400, Some("invalid_request")));
    // A revoked machine: re-enroll is 409 revoked.
    w.invite("agent-c", MachineKind::Agent, JOIN, NOW + 600);
    let req = enroll_request("agent-c", JOIN, &kp);
    assert_eq!(w.enroll(&req).await.0, 200);
    w.revoke("agent-c");
    let (status, body) = w.enroll(&req).await;
    assert_eq!((status, body["code"].as_str()), (409, Some("revoked")));
}

#[tokio::test]
async fn a_signed_request_reaches_the_handler_and_refusals_are_401() {
    let w = world().await;
    let kp = keypair();
    w.invite("agent-a", MachineKind::Agent, JOIN, NOW + 600);
    assert_eq!(w.enroll(&enroll_request("agent-a", JOIN, &kp)).await.0, 200);
    let body = b"hello";
    // A valid signature reaches the handler with the machine attached.
    let res = w.signed_post(&kp, "agent-a", "/v1/echo?x=1", NOW, 1, body).send().await.unwrap();
    let (status, got) = reply(res).await;
    assert_eq!(status, 200);
    assert_eq!(got, json!({ "machine": "agent-a", "bytes": body.len() }));
    // The same nonce again: 401 replayed.
    let res = w.signed_post(&kp, "agent-a", "/v1/echo?x=1", NOW, 1, body).send().await.unwrap();
    let (status, got) = reply(res).await;
    assert_eq!((status, got["code"].as_str()), (401, Some("replayed")));
    // A stale timestamp: 401 stale with the server's Unix time.
    let res = w.signed_post(&kp, "agent-a", "/v1/echo", NOW - 301, 2, body).send().await.unwrap();
    let (status, got) = reply(res).await;
    assert_eq!((status, got["code"].as_str()), (401, Some("stale")));
    assert_eq!(got["server_time"], json!(NOW));
    // No signature headers: 401 missing_header.
    let res = w.http.post(format!("{}/v1/echo", w.url)).body(body.to_vec()).send().await.unwrap();
    let (status, got) = reply(res).await;
    assert_eq!((status, got["code"].as_str()), (401, Some("missing_header")));
    // A tampered body: 401 bad_signature.
    let h = sign_request(&kp, "POST", "/v1/echo", "agent-a", NOW, &nonce(3), b"hello");
    let res = w
        .http
        .post(format!("{}/v1/echo", w.url))
        .headers(h.to_header_map())
        .body(b"tampered".to_vec())
        .send()
        .await
        .unwrap();
    let (status, got) = reply(res).await;
    assert_eq!((status, got["code"].as_str()), (401, Some("bad_signature")));
    // A revoked machine: 401 revoked.
    w.revoke("agent-a");
    let res = w.signed_post(&kp, "agent-a", "/v1/echo", NOW, 4, body).send().await.unwrap();
    let (status, got) = reply(res).await;
    assert_eq!((status, got["code"].as_str()), (401, Some("revoked")));
}

#[tokio::test]
async fn an_oversized_signed_body_is_413_before_verification() {
    let w = world().await;
    let kp = keypair();
    w.invite("agent-a", MachineKind::Agent, JOIN, NOW + 600);
    assert_eq!(w.enroll(&enroll_request("agent-a", JOIN, &kp)).await.0, 200);
    let big = [b'x'; 65];
    let res = w.signed_post(&kp, "agent-a", "/v1/echo", NOW, 5, &big).send().await.unwrap();
    let (status, got) = reply(res).await;
    assert_eq!((status, got["code"].as_str()), (413, Some("payload_too_large")));
}
