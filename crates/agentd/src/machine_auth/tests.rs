//! `crates/agentd/src/machine_auth.rs` against a local axum mock of
//! fleetd's `:8081`: key storage, signing, enrollment and pass bootstrap.

use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::uri::PathAndQuery;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use daffy_core::FakeClock;
use daffy_core::fleet::machines::{
    EnrollRequest, HDR_BODY_SHA256, HDR_MACHINE, HDR_NONCE, HDR_SIGNATURE, HDR_TIMESTAMP,
    MachineKind, canonical_string, hex_decode, hex_encode, sha256_hex,
};
use daffy_core::fleet::vm_driver::PassUserData;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde_json::Value;

use super::{
    DEFAULT_MACHINE_KEY_PATH, MachineAuthError, MachineKey, MachineSigner, SignedClient,
    bootstrap_pass, enroll, path_and_query, random_nonce_hex, sign,
};

const NOW: i64 = 1_767_225_600;
const MACHINE: &str = "example-fleet-r1-pass1";
const JOIN_TOKEN: &str = "example-join-token";

type SeenEnrolls = Arc<Mutex<Vec<EnrollRequest>>>;
type SeenCaptured = Arc<Mutex<Vec<Captured>>>;

fn nonce_hex(n: u8) -> String {
    hex_encode(&[n; 16])
}

fn verifies(key: &MachineKey, canonical: &str, signature_hex: &str) -> bool {
    let public_key = hex_decode(&key.public_key_hex()).unwrap();
    let signature = hex_decode(signature_hex).unwrap();
    UnparsedPublicKey::new(&ED25519, public_key.as_slice())
        .verify(canonical.as_bytes(), &signature)
        .is_ok()
}

fn assert_refused(err: &MachineAuthError, want: (u16, &str, &str)) {
    let MachineAuthError::Enroll { status, code, message } = err else {
        panic!("expected Enroll, got {err}");
    };
    assert_eq!((*status, code.as_str(), message.as_str()), want);
}

#[derive(Clone)]
struct EnrollMock {
    status: u16,
    body: &'static str,
    seen: SeenEnrolls,
}

async fn enroll_mock(State(mock): State<EnrollMock>, body: Bytes) -> Response {
    if let Ok(req) = serde_json::from_slice::<EnrollRequest>(&body) {
        mock.seen.lock().unwrap().push(req);
    }
    let status = StatusCode::from_u16(mock.status).unwrap();
    if let Ok(value) = serde_json::from_str::<Value>(mock.body) {
        (status, Json(value)).into_response()
    } else {
        (status, mock.body).into_response()
    }
}

async fn enroll_server(status: u16, body: &'static str) -> (String, SeenEnrolls) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mock = EnrollMock { status, body, seen: Arc::clone(&seen) };
    let app = Router::new().route("/v1/enroll", post(enroll_mock)).with_state(mock);
    (serve(app).await, seen)
}

#[derive(Clone, Default)]
struct Captured {
    method: String,
    path_and_query: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

async fn echo_mock(
    State(seen): State<SeenCaptured>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path_and_query = uri.path_and_query().map_or("/", PathAndQuery::as_str).to_owned();
    seen.lock().unwrap().push(Captured {
        method: method.as_str().to_owned(),
        path_and_query,
        headers,
        body: body.to_vec(),
    });
    (StatusCode::OK, "ok").into_response()
}

async fn echo_server() -> (String, SeenCaptured) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/v1/echo", get(echo_mock).post(echo_mock))
        .with_state(Arc::clone(&seen));
    (serve(app).await, seen)
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

fn signed_client(base: &str, key: Arc<MachineKey>) -> SignedClient {
    SignedClient::new(reqwest::Client::new(), base, MACHINE, key, Arc::new(FakeClock::default()))
}

fn pass_user_data(base: &str) -> PassUserData {
    PassUserData {
        schema: 1,
        fleet: "example-fleet".to_owned(),
        machine: MACHINE.to_owned(),
        role: "pass".to_owned(),
        run_id: 1,
        pass: 1,
        fleetd_url: base.to_owned(),
        join_token: JOIN_TOKEN.to_owned(),
        join_expires_at: NOW + 600,
        release_tag: "build-0123456789ab".to_owned(),
    }
}

#[test]
fn key_round_trip_saves_0600_and_loads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("machine.key");
    let key = MachineKey::generate().unwrap();
    key.save_0600(&path).unwrap();
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let loaded = MachineKey::load(&path).unwrap();
    assert_eq!(loaded.public_key_hex(), key.public_key_hex());
    assert_eq!(key.public_key_hex().len(), 64);
    let nonce = nonce_hex(3);
    let signed = loaded.sign_request("POST", "/v1/x", "example-fleet", NOW, &nonce, b"body");
    let digest = sha256_hex(b"body");
    let canonical = canonical_string("POST", "/v1/x", "example-fleet", NOW, &nonce, &digest);
    assert!(verifies(&key, &canonical, &signed.signature));
    assert_eq!(DEFAULT_MACHINE_KEY_PATH, "/var/lib/daffy/machine.key");
}

#[test]
fn save_0600_owns_the_key_like_its_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("machine.key");
    MachineKey::generate().unwrap().save_0600(&path).unwrap();
    let dir_meta = fs::metadata(dir.path()).unwrap();
    let key_meta = fs::metadata(&path).unwrap();
    assert_eq!((key_meta.uid(), key_meta.gid()), (dir_meta.uid(), dir_meta.gid()));
    let mode = key_meta.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn load_rejects_wide_permissions_and_directories() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("machine.key");
    MachineKey::generate().unwrap().save_0600(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let err = MachineKey::load(&path).unwrap_err();
    assert!(matches!(&err, MachineAuthError::Key(_)), "{err}");
    assert!(err.to_string().contains("0600"), "{err}");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    let err = MachineKey::load(&path).unwrap_err();
    assert!(matches!(&err, MachineAuthError::Key(_)), "{err}");
    let err = MachineKey::load(dir.path()).unwrap_err();
    assert!(matches!(&err, MachineAuthError::Key(_)), "{err}");
    let err = MachineKey::load(&dir.path().join("absent")).unwrap_err();
    assert!(matches!(&err, MachineAuthError::Io(_)), "{err}");
}

#[test]
fn debug_redacts_key_material() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("machine.key");
    let key = MachineKey::generate().unwrap();
    key.save_0600(&path).unwrap();
    let pkcs8_hex = hex_encode(&fs::read(&path).unwrap());
    let shown = format!("{key:?}");
    assert!(shown.contains("MachineKey"), "{shown}");
    assert!(shown.contains("redacted"), "{shown}");
    assert!(!shown.contains(&pkcs8_hex), "{shown}");
    assert!(!shown.contains(&pkcs8_hex[..32]), "{shown}");
    assert!(shown.contains(&key.public_key_hex()), "{shown}");
}

#[test]
fn sign_request_verifies_and_any_change_fails() {
    let key = MachineKey::generate().unwrap();
    let nonce = nonce_hex(7);
    let body = b"{\"hello\":1}";
    let signed = key.sign_request("post", "/v1/echo?x=1", "example-fleet", NOW, &nonce, body);
    assert_eq!(signed.machine, "example-fleet");
    assert_eq!(signed.timestamp, NOW);
    assert_eq!(signed.nonce, nonce);
    assert_eq!(signed.body_sha256, sha256_hex(body));
    assert_eq!(signed.signature.len(), 128);
    assert!(signed.signature.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    let names = signed.header_pairs().map(|(name, _)| name);
    let want = [HDR_MACHINE, HDR_TIMESTAMP, HDR_NONCE, HDR_BODY_SHA256, HDR_SIGNATURE];
    assert_eq!(names, want);
    let digest = sha256_hex(body);
    let good = canonical_string("POST", "/v1/echo?x=1", "example-fleet", NOW, &nonce, &digest);
    assert!(verifies(&key, &good, &signed.signature));
    let other = sha256_hex(b"other");
    let altered = [
        canonical_string("PUT", "/v1/echo?x=1", "example-fleet", NOW, &nonce, &digest),
        canonical_string("POST", "/v1/echo?x=2", "example-fleet", NOW, &nonce, &digest),
        canonical_string("POST", "/v1/echo?x=1", "other-fleet", NOW, &nonce, &digest),
        canonical_string("POST", "/v1/echo?x=1", "example-fleet", NOW + 1, &nonce, &digest),
        canonical_string("POST", "/v1/echo?x=1", "example-fleet", NOW, &nonce_hex(8), &digest),
        canonical_string("POST", "/v1/echo?x=1", "example-fleet", NOW, &nonce, &other),
    ];
    for text in altered {
        assert!(!verifies(&key, &text, &signed.signature), "{text}");
    }
}

#[test]
fn path_and_query_keeps_raw_path_and_query() {
    let with_query =
        reqwest::Url::parse("http://127.0.0.1:8081/v1/commands?wait=25&x=a%20b").unwrap();
    assert_eq!(path_and_query(&with_query), "/v1/commands?wait=25&x=a%20b");
    let plain = reqwest::Url::parse("http://127.0.0.1:8081/v1/state").unwrap();
    assert_eq!(path_and_query(&plain), "/v1/state");
    let root = reqwest::Url::parse("http://127.0.0.1:8081").unwrap();
    assert_eq!(path_and_query(&root), "/");
}

#[test]
fn random_nonce_is_32_lowercase_hex() {
    let a = random_nonce_hex().unwrap();
    let b = random_nonce_hex().unwrap();
    assert_eq!(a.len(), 32);
    assert!(a.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')));
    assert_ne!(a, b);
}

#[test]
fn signed_client_rejects_a_relative_path() {
    let key = Arc::new(MachineKey::generate().unwrap());
    let client = signed_client("http://127.0.0.1:8081", key);
    let Err(err) = client.request(reqwest::Method::GET, "v1/state", b"") else {
        panic!("expected a URL error");
    };
    assert!(matches!(&err, MachineAuthError::Url(_)), "{err}");
}

#[tokio::test]
async fn enroll_maps_200_and_refusals() {
    let req = EnrollRequest {
        machine: MACHINE.to_owned(),
        join_token: JOIN_TOKEN.to_owned(),
        public_key: "aa".repeat(32),
    };
    let ok = r#"{"machine":"example-fleet-r1-pass1","kind":"pass","enrolled_at":1767225600}"#;
    let (base, seen) = enroll_server(200, ok).await;
    let client = reqwest::Client::new();
    let enrolled = enroll(&client, &format!("{base}/"), &req).await.unwrap();
    assert_eq!(enrolled.machine, MACHINE);
    assert_eq!(enrolled.kind, MachineKind::Pass);
    assert_eq!(enrolled.enrolled_at, NOW);
    let sent = seen.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0], req);
    let refused = r#"{"error":"machine is already enrolled","code":"already_enrolled"}"#;
    let (base, _) = enroll_server(409, refused).await;
    let err = enroll(&client, &base, &req).await.unwrap_err();
    assert_refused(&err, (409, "already_enrolled", "machine is already enrolled"));
    let (base, _) = enroll_server(502, "  Bad Gateway \n").await;
    let err = enroll(&client, &base, &req).await.unwrap_err();
    assert_refused(&err, (502, "http_502", "Bad Gateway"));
}

#[tokio::test]
async fn signed_client_signs_a_post_with_its_body() {
    let (base, seen) = echo_server().await;
    let key = Arc::new(MachineKey::generate().unwrap());
    let client = signed_client(&format!("{base}/"), Arc::clone(&key));
    let body: &[u8] = b"{\"hello\":1}";
    let res = client
        .request(reqwest::Method::POST, "/v1/echo?wait=25", body)
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    let captured = seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    let echo = &captured[0];
    assert_eq!(echo.method, "POST");
    assert_eq!(echo.path_and_query, "/v1/echo?wait=25");
    assert_eq!(echo.body, body);
    let headers = &echo.headers;
    for name in [HDR_MACHINE, HDR_TIMESTAMP, HDR_NONCE, HDR_BODY_SHA256, HDR_SIGNATURE] {
        assert!(headers.contains_key(name), "{name}");
    }
    let get = |name: &str| headers.get(name).unwrap().to_str().unwrap().to_owned();
    assert_eq!(get(HDR_MACHINE), MACHINE);
    assert_eq!(get(HDR_TIMESTAMP), NOW.to_string());
    let nonce = get(HDR_NONCE);
    assert_eq!(nonce.len(), 32);
    let digest = sha256_hex(body);
    assert_eq!(get(HDR_BODY_SHA256), digest);
    let signature = get(HDR_SIGNATURE);
    assert_eq!(signature.len(), 128);
    let canonical = canonical_string("POST", "/v1/echo?wait=25", MACHINE, NOW, &nonce, &digest);
    assert!(verifies(&key, &canonical, &signature));
}

#[tokio::test]
async fn signed_client_signs_a_get_with_an_empty_body() {
    let (base, seen) = echo_server().await;
    let key = Arc::new(MachineKey::generate().unwrap());
    let client = signed_client(&base, Arc::clone(&key));
    let req = client.request(reqwest::Method::GET, "/v1/echo", b"").unwrap();
    let res = req.send().await.unwrap();
    assert_eq!(res.status().as_u16(), 200);
    let captured = seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    let echo = &captured[0];
    assert_eq!(echo.method, "GET");
    assert_eq!(echo.path_and_query, "/v1/echo");
    assert_eq!(echo.body, b"");
    let get = |name: &str| echo.headers.get(name).unwrap().to_str().unwrap().to_owned();
    assert_eq!(get(HDR_TIMESTAMP), NOW.to_string());
    let digest = sha256_hex(b"");
    assert_eq!(get(HDR_BODY_SHA256), digest);
    let nonce = get(HDR_NONCE);
    let canonical = canonical_string("GET", "/v1/echo", MACHINE, NOW, &nonce, &digest);
    assert!(verifies(&key, &canonical, &get(HDR_SIGNATURE)));
}

#[tokio::test]
async fn bootstrap_pass_enrolls_clears_token_and_removes_user_data() {
    let ok = r#"{"machine":"example-fleet-r1-pass1","kind":"pass","enrolled_at":1767225600}"#;
    let (base, seen) = enroll_server(200, ok).await;
    let dir = tempfile::tempdir().unwrap();
    let user_data_path = dir.path().join("user_data.json");
    let key_path = dir.path().join("keys").join("machine.key");
    fs::write(&user_data_path, pass_user_data(&base).to_json().unwrap()).unwrap();
    let client = reqwest::Client::new();
    let got = bootstrap_pass(&client, &user_data_path, &key_path, true).await.unwrap();
    let (enrolled, pass) = got;
    assert_eq!(enrolled.machine, MACHINE);
    assert_eq!(enrolled.kind, MachineKind::Pass);
    assert_eq!(enrolled.enrolled_at, NOW);
    assert_eq!(pass.machine, MACHINE);
    assert_eq!(pass.fleet, "example-fleet");
    assert_eq!(pass.join_token, "");
    assert!(!user_data_path.exists());
    let mode = fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let key = MachineKey::load(&key_path).unwrap();
    let sent = seen.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].machine, MACHINE);
    assert_eq!(sent[0].join_token, JOIN_TOKEN);
    assert_eq!(sent[0].public_key, key.public_key_hex());
}

#[tokio::test]
async fn bootstrap_pass_keeps_user_data_and_key_when_enroll_fails() {
    let refused = r#"{"error":"join token is invalid","code":"invalid_token"}"#;
    let (base, _) = enroll_server(401, refused).await;
    let dir = tempfile::tempdir().unwrap();
    let user_data_path = dir.path().join("user_data.json");
    let key_path = dir.path().join("machine.key");
    fs::write(&user_data_path, pass_user_data(&base).to_json().unwrap()).unwrap();
    fs::write(&key_path, b"existing-key").unwrap();
    fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).unwrap();
    let client = reqwest::Client::new();
    let err = bootstrap_pass(&client, &user_data_path, &key_path, true).await.unwrap_err();
    assert_refused(&err, (401, "invalid_token", "join token is invalid"));
    assert!(user_data_path.exists());
    assert_eq!(fs::read(&key_path).unwrap(), b"existing-key");
    let fresh_path = dir.path().join("fresh.key");
    let err = bootstrap_pass(&client, &user_data_path, &fresh_path, true).await.unwrap_err();
    assert_refused(&err, (401, "invalid_token", "join token is invalid"));
    assert!(!fresh_path.exists(), "a failed enroll writes no key");
}

#[test]
fn sign_leaves_a_request_unsigned_without_a_signer() {
    let url = "http://127.0.0.1:8081/v1/x";
    let req = reqwest::Client::new().post(url);
    let built = sign(None, req, &reqwest::Method::POST, url, b"hi").unwrap().build().unwrap();
    for name in [HDR_MACHINE, HDR_TIMESTAMP, HDR_NONCE, HDR_BODY_SHA256, HDR_SIGNATURE] {
        assert!(built.headers().get(name).is_none(), "{name}");
    }
}

#[test]
fn sign_attaches_five_headers_that_verify() {
    let key = Arc::new(MachineKey::generate().unwrap());
    let signer =
        MachineSigner::new(Arc::clone(&key), "example-fleet", Arc::new(FakeClock::default()));
    let url = "http://127.0.0.1:8081/v1/x?y=1";
    let body = b"{\"a\":1}";
    let req = reqwest::Client::new().post(url);
    let built =
        sign(Some(&signer), req, &reqwest::Method::POST, url, body).unwrap().build().unwrap();
    let header = |name: &str| built.headers().get(name).unwrap().to_str().unwrap().to_owned();
    let (machine, timestamp, nonce, digest, signature) = (
        header(HDR_MACHINE),
        header(HDR_TIMESTAMP),
        header(HDR_NONCE),
        header(HDR_BODY_SHA256),
        header(HDR_SIGNATURE),
    );
    assert_eq!(machine, "example-fleet");
    assert_eq!(digest, sha256_hex(body));
    let ts: i64 = timestamp.parse().unwrap();
    assert_eq!(ts, NOW);
    let canonical = canonical_string("POST", "/v1/x?y=1", &machine, ts, &nonce, &digest);
    assert!(verifies(&key, &canonical, &signature));
}

#[test]
fn sign_rejects_a_bad_url_when_a_signer_is_set() {
    let key = Arc::new(MachineKey::generate().unwrap());
    let signer = MachineSigner::new(key, "example-fleet", Arc::new(FakeClock::default()));
    let req = reqwest::Client::new().get("http://127.0.0.1:8081/v1/x");
    let err = sign(Some(&signer), req, &reqwest::Method::GET, "not a url", b"").unwrap_err();
    assert!(matches!(err, MachineAuthError::Url(_)), "{err}");
}
