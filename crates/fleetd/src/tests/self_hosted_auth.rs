//! `fleetd/self-hosted.md` Step 3 integration tests through real `:8000`,
//! `:8001` and `:8081` listeners: listener isolation, reverse-proxy operator
//! auth, startup refusals, and Ed25519 `:8081` auth/enrollment with
//! `http::Caller` and `http::Run` extraction.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use daffy_core::Clock;
use daffy_core::FakeClock;
use daffy_core::fleet::Schema;
use daffy_core::fleet::auth::Operators;
use daffy_core::fleet::auth::proxy::{
    HEADER_OPERATOR_EMAIL, HEADER_OPERATOR_ID, HEADER_SECRET, OperatorAuth, ProxySecrets,
};
use daffy_core::fleet::machines::{
    EnrollRequest, HDR_BODY_SHA256, HDR_MACHINE, HDR_NONCE, HDR_SIGNATURE, HDR_TIMESTAMP,
    MachineKind, hex_encode, invite_machine, revoke_machine,
};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{PROBE, SUPERVISION_TABLES, dashboard_reads, options};
use crate::feature::{Feature, Parts};
use crate::http::Run;
use crate::machines::{self, sign_request};
use crate::{Fleet, Fleetd, features};

const CUR_SECRET: &str = "0123456789abcdef0123456789abcdef";
const PREV_SECRET: &str = "fedcba9876543210fedcba9876543210";
const DASH_ORIGIN: &str = "https://fleet.exe.xyz:8000";
const JOIN_TOKEN: &str = "join-token-for-self-hosted-test";

async fn pass_ping(r: Run) -> String {
    format!("r{}-pass{}", r.run, r.pass)
}

fn pass_probe_mount(_: &Fleet) -> Parts {
    Parts::new().agent(Router::new().route("/proc/ping", get(pass_ping)))
}

const PASS_PROBE: Feature = Feature {
    schema: Schema { feature: "pass_probe", migrations: &[] },
    recover: crate::no_recover,
    mount: pass_probe_mount,
};

const SELF_HOSTED_FEATURES: &[Feature] = &[
    features::base::FEATURE,
    features::definitions::FEATURE,
    SUPERVISION_TABLES,
    dashboard_reads::PROXY_TABLES,
    dashboard_reads::GATEWAY_TABLES,
    features::dashboard::FEATURE,
    PROBE,
    machines::FEATURE,
    PASS_PROBE,
];

fn keypair() -> Ed25519KeyPair {
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
}

fn nonce_hex(n: u8) -> String {
    hex_encode(&[n; 16])
}

async fn start_proxy(dir: &TempDir, fleet_vm: &str) -> (Fleetd, Arc<FakeClock>) {
    let clock = Arc::new(FakeClock::default());
    let mut o = options(dir.path(), &clock, SELF_HOSTED_FEATURES);
    o.agent_listen = Some("127.0.0.1:0".parse().unwrap());
    let mut ops = Operators::full(["op-rw"]);
    ops.add("op-ro ro").unwrap();
    o.settings.operators = ops;
    o.settings.proxy.operator_auth = OperatorAuth::Proxy;
    o.settings.proxy.proxy_secrets = ProxySecrets::new(Some(CUR_SECRET), Some(PREV_SECRET));
    o.settings.proc.fleet_vm = fleet_vm.to_owned();
    (crate::start(o).await.unwrap(), clock)
}

async fn send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
    let mut req = reqwest::Client::new().request(method, format!("http://{addr}{path}"));
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    if !body.is_empty() {
        req = req.body(body.to_owned());
    }
    let res = req.send().await.unwrap();
    (res.status().as_u16(), res.text().await.unwrap())
}

fn signed_headers(
    kp: &Ed25519KeyPair,
    method: &str,
    path_and_query: &str,
    machine: &str,
    ts: i64,
    nonce: u8,
    body: &[u8],
) -> Vec<(&'static str, String)> {
    let h = sign_request(kp, method, path_and_query, machine, ts, &nonce_hex(nonce), body);
    vec![
        (HDR_MACHINE, h.machine),
        (HDR_TIMESTAMP, h.timestamp.to_string()),
        (HDR_NONCE, h.nonce),
        (HDR_BODY_SHA256, h.body_sha256),
        (HDR_SIGNATURE, h.signature),
    ]
}

fn as_pairs<'a>(headers: &'a [(&'static str, String)]) -> Vec<(&'a str, &'a str)> {
    headers.iter().map(|(k, v)| (*k, v.as_str())).collect()
}

fn code_of(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap();
    v["code"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn proxy_mode_refuses_non_loopback_listen_or_missing_secret() {
    let dir = TempDir::new().unwrap();
    let clock = Arc::new(FakeClock::default());

    let mut non_loop = options(dir.path(), &clock, &[features::base::FEATURE, PROBE]);
    non_loop.listen = "0.0.0.0:0".parse().unwrap();
    non_loop.settings.proxy.operator_auth = OperatorAuth::Proxy;
    non_loop.settings.proxy.proxy_secrets = ProxySecrets::new(Some(CUR_SECRET), None);
    let err = crate::start(non_loop).await.err().unwrap();
    assert!(err.error.contains("loopback"), "{}", err.error);

    let mut no_secret = options(dir.path(), &clock, &[features::base::FEATURE, PROBE]);
    no_secret.settings.proxy.operator_auth = OperatorAuth::Proxy;
    no_secret.settings.proxy.proxy_secrets = ProxySecrets::default();
    let err = crate::start(no_secret).await.err().unwrap();
    assert!(err.error.contains("proxy secret"), "{}", err.error);
}

async fn enroll_http(addr: SocketAddr, machine: &str, kp: &Ed25519KeyPair) -> (u16, String) {
    let req = serde_json::to_string(&EnrollRequest {
        machine: machine.into(),
        join_token: JOIN_TOKEN.into(),
        public_key: hex_encode(kp.public_key().as_ref()),
    })
    .unwrap();
    let ct = [("content-type", "application/json")];
    send(addr, "POST", "/v1/enroll", &ct, &req).await
}

#[tokio::test(flavor = "multi_thread")]
async fn proxy_auth_rejects_bad_secret_and_unlisted_operator() {
    let dir = TempDir::new().unwrap();
    let (fleetd, _) = start_proxy(&dir, "myfleet").await;
    let op_addr = fleetd.agent_addr();

    // Missing or wrong proxy secret fails closed with 401 before static/route/allowlist checks.
    for path in ["/", "/static/daffy.css", "/v1/whoami"] {
        let (st, body) = send(op_addr, "GET", path, &[], "").await;
        assert_eq!((st, code_of(&body)), (401, "unauthorized".into()), "{path}: {body}");
    }
    let bad = [(HEADER_SECRET, "wrong-secret"), (HEADER_OPERATOR_ID, "op-rw")];
    let (st, body) = send(op_addr, "GET", "/", &bad, "").await;
    assert_eq!((st, code_of(&body)), (401, "unauthorized".into()), "{body}");

    // X-Exedev-* headers are ignored in proxy mode.
    let exedev = [("x-exedev-userid", "op-rw"), ("x-exedev-source-vm", "alpha")];
    assert_eq!(send(op_addr, "GET", "/", &exedev, "").await.0, 401);

    // Unlisted operator gets 403 not_operator.
    let stranger = [(HEADER_SECRET, CUR_SECRET), (HEADER_OPERATOR_ID, "op-unknown")];
    let (st, body) = send(op_addr, "GET", "/", &stranger, "").await;
    assert_eq!(st, 403, "{body}");
    assert!(body.contains("op-unknown"), "{body}");

    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn proxy_auth_and_dual_listener_isolation() {
    let dir = TempDir::new().unwrap();
    let (fleetd, _) = start_proxy(&dir, "myfleet").await;
    let op_addr = fleetd.agent_addr();
    let pub_addr = fleetd.public_addr();
    let agent_addr = fleetd.agent_api_addr().unwrap();

    // Current and previous secrets both allow listed operators on `/`.
    let rw = [
        (HEADER_SECRET, CUR_SECRET),
        (HEADER_OPERATOR_ID, "op-rw"),
        (HEADER_OPERATOR_EMAIL, "op@example.com"),
    ];
    let prev = [(HEADER_SECRET, PREV_SECRET), (HEADER_OPERATOR_ID, "op-rw")];
    assert_eq!(send(op_addr, "GET", "/", &rw, "").await.0, 200);
    assert_eq!(send(op_addr, "GET", "/", &prev, "").await.0, 200);

    // `/v1/*` is unmounted on `:8000` in proxy mode even for an authenticated operator.
    assert_eq!(send(op_addr, "GET", "/v1/whoami", &rw, "").await.0, 404);

    // Read-only operator gets 200 on GET, 403 on POST; RW needs matching Origin.
    let ro = [(HEADER_SECRET, CUR_SECRET), (HEADER_OPERATOR_ID, "op-ro")];
    let ro_post =
        [(HEADER_SECRET, CUR_SECRET), (HEADER_OPERATOR_ID, "op-ro"), ("origin", DASH_ORIGIN)];
    let cross = [
        (HEADER_SECRET, CUR_SECRET),
        (HEADER_OPERATOR_ID, "op-rw"),
        ("origin", "https://evil.example"),
    ];
    let ok_post =
        [(HEADER_SECRET, CUR_SECRET), (HEADER_OPERATOR_ID, "op-rw"), ("origin", DASH_ORIGIN)];
    assert_eq!(send(op_addr, "GET", "/", &ro, "").await.0, 200);
    assert_eq!(send(op_addr, "POST", "/probe", &ro_post, "").await.0, 403);
    assert_eq!(send(op_addr, "POST", "/probe", &cross, "").await.0, 403);
    assert_eq!(send(op_addr, "POST", "/probe", &ok_post, "").await.0, 200);

    // `:8081` serves no dashboard or `/chat`, and ignores proxy headers on `/v1/*`.
    assert_eq!(send(agent_addr, "GET", "/", &rw, "").await.0, 404);
    assert_eq!(send(agent_addr, "GET", "/chat", &rw, "").await.0, 404);
    assert_eq!(send(agent_addr, "GET", "/v1/whoami", &rw, "").await.0, 401);

    // `:8001` serves neither `/` nor `/v1/*`.
    assert_eq!(send(pub_addr, "GET", "/", &[], "").await.0, 404);
    assert_eq!(send(pub_addr, "GET", "/v1/whoami", &[], "").await.0, 404);

    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_listener_enrolls_and_verifies_ed25519() {
    let dir = TempDir::new().unwrap();
    let (fleetd, clock) = start_proxy(&dir, "myfleet").await;
    let agent_addr = fleetd.agent_api_addr().unwrap();
    let now = clock.now().as_millis() / 1000;
    let agent_kp = keypair();
    fleetd
        .fleet()
        .write(|db| {
            invite_machine(db, "alpha", MachineKind::Agent, JOIN_TOKEN, now + 600, now).unwrap();
            Ok(())
        })
        .unwrap();

    // Unauthenticated POST /v1/enroll succeeds once; second enroll is 409 already_enrolled.
    let (st, body) = enroll_http(agent_addr, "alpha", &agent_kp).await;
    assert_eq!(st, 200, "{body}");
    let (st, body) = enroll_http(agent_addr, "alpha", &agent_kp).await;
    assert_eq!((st, code_of(&body)), (409, "already_enrolled".into()), "{body}");

    // Full `/v1/whoami?wait=1` URI is verified outside `.nest("/v1", ...)`.
    let hdrs = signed_headers(&agent_kp, "GET", "/v1/whoami?wait=1", "alpha", now, 1, b"");
    let (st, body) = send(agent_addr, "GET", "/v1/whoami?wait=1", &as_pairs(&hdrs), "").await;
    assert_eq!((st, body.as_str()), (200, "alpha"));

    // Replay returns 401 replayed.
    let (st, body) = send(agent_addr, "GET", "/v1/whoami?wait=1", &as_pairs(&hdrs), "").await;
    assert_eq!((st, code_of(&body)), (401, "replayed".into()), "{body}");

    // Stale timestamp returns 401 stale with server_time.
    let stale = signed_headers(&agent_kp, "GET", "/v1/whoami", "alpha", now - 301, 2, b"");
    let (st, body) = send(agent_addr, "GET", "/v1/whoami", &as_pairs(&stale), "").await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!((st, v["code"].as_str(), &v["server_time"]), (401, Some("stale"), &json!(now)));

    // Tampered body returns 401 bad_signature.
    let tam = signed_headers(&agent_kp, "POST", "/v1/whoami", "alpha", now, 3, b"orig");
    let (st, body) = send(agent_addr, "POST", "/v1/whoami", &as_pairs(&tam), "tampered").await;
    assert_eq!((st, code_of(&body)), (401, "bad_signature".into()), "{body}");

    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_listener_enforces_pass_paths_and_revocation() {
    let dir = TempDir::new().unwrap();
    let (fleetd, clock) = start_proxy(&dir, "myfleet").await;
    let agent_addr = fleetd.agent_api_addr().unwrap();
    let now = clock.now().as_millis() / 1000;
    let agent_kp = keypair();
    let pass_kp = keypair();
    fleetd
        .fleet()
        .write(|db| {
            invite_machine(db, "alpha", MachineKind::Agent, JOIN_TOKEN, now + 600, now).unwrap();
            invite_machine(db, "myfleet-r7-pass1", MachineKind::Pass, JOIN_TOKEN, now + 600, now)
                .unwrap();
            Ok(())
        })
        .unwrap();

    // Enrolled pass can call `/v1/proc/ping` (extracts `Run`), refused on `/v1/whoami`.
    assert_eq!(enroll_http(agent_addr, "myfleet-r7-pass1", &pass_kp).await.0, 200);
    let p_ok = signed_headers(&pass_kp, "GET", "/v1/proc/ping", "myfleet-r7-pass1", now, 4, b"");
    let (st, body) = send(agent_addr, "GET", "/v1/proc/ping", &as_pairs(&p_ok), "").await;
    assert_eq!((st, body.as_str()), (200, "r7-pass1"));
    let p_no = signed_headers(&pass_kp, "GET", "/v1/whoami", "myfleet-r7-pass1", now, 5, b"");
    let (st, body) = send(agent_addr, "GET", "/v1/whoami", &as_pairs(&p_no), "").await;
    assert_eq!((st, code_of(&body)), (403, "run_not_allowed".into()), "{body}");

    // Revoking immediately rejects requests with 401 revoked.
    assert_eq!(enroll_http(agent_addr, "alpha", &agent_kp).await.0, 200);
    fleetd.fleet().write(|db| revoke_machine(db, "alpha", now)).unwrap();
    let rev = signed_headers(&agent_kp, "GET", "/v1/whoami", "alpha", now, 6, b"");
    let (st, body) = send(agent_addr, "GET", "/v1/whoami", &as_pairs(&rev), "").await;
    assert_eq!((st, code_of(&body)), (401, "revoked".into()), "{body}");

    fleetd.stop().await;
}
