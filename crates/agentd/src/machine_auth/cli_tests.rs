//! Tests of [`super`] (`agentd enroll`, `agentd pass-bootstrap`,
//! `agentd signed-get`, `--machine-key`): a local axum mock of fleetd's
//! `:8081` `/v1/enroll` and `/v1/definition`.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::uri::PathAndQuery;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use daffy_core::FakeClock;
use daffy_core::fleet::machines::{
    EnrollRequest, HDR_BODY_SHA256, HDR_MACHINE, HDR_NONCE, HDR_SIGNATURE, HDR_TIMESTAMP,
    canonical_string, hex_decode, hex_encode, sha256_hex,
};
use daffy_core::fleet::vm_driver::PassUserData;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde_json::Value;

use super::{MachineArgs, PassBootstrap};
use crate::exit;
use crate::machine_auth::MachineKey;

const MACHINE: &str = "example-machine";
const JOIN_TOKEN: &str = "example-join-token-9f3a";

type SeenEnrolls = Arc<Mutex<Vec<EnrollRequest>>>;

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

/// An `/v1/enroll` mock on a background thread: the base URL and the
/// requests it received.
fn enroll_server(status: u16, body: &'static str) -> (String, SeenEnrolls) {
    let seen: SeenEnrolls = Arc::new(Mutex::new(Vec::new()));
    let mock = EnrollMock { status, body, seen: Arc::clone(&seen) };
    let app = Router::new().route("/v1/enroll", post(enroll_mock)).with_state(mock);
    (serve(app), seen)
}

/// Serves `app` on a background thread: its base URL.
fn serve(app: Router) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let _server = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let _ = axum::serve(listener, app).await;
        });
    });
    format!("http://{addr}")
}

type SeenGets = Arc<Mutex<Vec<(String, HeaderMap)>>>;

#[derive(Clone)]
struct GetMock {
    status: u16,
    body: &'static str,
    seen: SeenGets,
}

async fn get_mock(State(mock): State<GetMock>, uri: Uri, headers: HeaderMap) -> Response {
    let path_and_query = uri.path_and_query().map_or("/", PathAndQuery::as_str).to_owned();
    mock.seen.lock().unwrap().push((path_and_query, headers));
    let status = StatusCode::from_u16(mock.status).unwrap();
    (status, mock.body).into_response()
}

/// A `/v1/definition` GET mock on a background thread: the base URL and the
/// requests it received.
fn get_server(status: u16, body: &'static str) -> (String, SeenGets) {
    let seen: SeenGets = Arc::new(Mutex::new(Vec::new()));
    let mock = GetMock { status, body, seen: Arc::clone(&seen) };
    let app = Router::new().route("/v1/definition", get(get_mock)).with_state(mock);
    (serve(app), seen)
}

/// Runs `agentd` with `args`: its code, stdout and stderr.
fn agentd(args: &[&str]) -> (u8, String, String) {
    let full: Vec<String> =
        std::iter::once("agentd".to_owned()).chain(args.iter().map(|a| (*a).to_owned())).collect();
    let (mut out, mut err): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    let code = crate::run(full, None, &mut out, &mut err);
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

/// The enrolled `200 OK` body for [`MACHINE`], as an agent.
const ENROLLED: &str = r#"{"machine":"example-machine","kind":"agent","enrolled_at":1767225600}"#;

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
        join_expires_at: 1_767_225_600 + 600,
        release_tag: "build-0123456789ab".to_owned(),
    }
}

#[test]
fn enroll_saves_a_0600_key_and_prints_no_secret() {
    let (base, seen) = enroll_server(200, ENROLLED);
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("machine.key");
    let (code, out, err) = agentd(&[
        "enroll",
        "--fleet-url",
        &base,
        "--machine",
        MACHINE,
        "--join-token",
        JOIN_TOKEN,
        "--key-path",
        &key_path.display().to_string(),
    ]);
    assert_eq!(code, exit::OK, "{out}{err}");
    assert_eq!(err, "");
    assert!(out.contains("enrolled example-machine (agent)"), "{out}");
    assert!(out.contains(&key_path.display().to_string()), "{out}");
    assert!(!out.contains(JOIN_TOKEN), "{out}");
    let bytes = fs::read(&key_path).unwrap();
    let pkcs8_hex = hex_encode(&bytes);
    assert!(!out.contains(&pkcs8_hex[..32]), "{out}");
    let perms = fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(perms, 0o600);
    let key = MachineKey::load(&key_path).unwrap();
    let sent = seen.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].machine, MACHINE);
    assert_eq!(sent[0].join_token, JOIN_TOKEN);
    assert_eq!(sent[0].public_key, key.public_key_hex());
}

#[test]
fn enroll_refusal_is_one_error_without_the_token() {
    let refused = r#"{"error":"join token is not valid for this machine","code":"invalid_token"}"#;
    let (base, _) = enroll_server(401, refused);
    let dir = tempfile::tempdir().unwrap();
    let run = |key: &str| {
        agentd(&[
            "enroll",
            "--fleet-url",
            &base,
            "--machine",
            MACHINE,
            "--join-token",
            JOIN_TOKEN,
            "--key-path",
            key,
        ])
    };
    let key_path = dir.path().join("machine.key");
    fs::write(&key_path, b"existing-key").unwrap();
    fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).unwrap();
    let (code, out, err) = run(&key_path.display().to_string());
    assert_eq!(code, exit::ERROR, "{out}{err}");
    assert_eq!(out, "");
    assert!(err.contains("invalid_token"), "{err}");
    assert!(err.contains("join token is not valid for this machine"), "{err}");
    assert!(!err.contains(JOIN_TOKEN), "{err}");
    assert_eq!(fs::read(&key_path).unwrap(), b"existing-key", "old key kept");
    let fresh = dir.path().join("fresh.key");
    let (code, out, err) = run(&fresh.display().to_string());
    assert_eq!(code, exit::ERROR, "{out}{err}");
    assert!(!fresh.exists(), "a refused enroll writes no key");
}

#[test]
fn enroll_checks_the_token_flags_before_anything_runs() {
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("machine.key");
    let key = key_path.display().to_string();
    let base = "http://127.0.0.1:1";
    let run = |extra: &[&str]| {
        let mut args =
            vec!["enroll", "--fleet-url", base, "--machine", MACHINE, "--key-path", key.as_str()];
        args.extend_from_slice(extra);
        agentd(&args)
    };
    let none: &[&str] = &[];
    let both: &[&str] = &["--join-token", JOIN_TOKEN, "--join-token-file", "/tmp/token"];
    let blank: &[&str] = &["--join-token", "  "];
    let missing: &[&str] = &["--join-token-file", "/nonexistent/dir/token"];
    let cases = [
        (none, "exactly one"),
        (both, "exactly one"),
        (blank, "printable ASCII"),
        (missing, "nonexistent"),
    ];
    for (extra, want) in cases {
        let (code, out, err) = run(extra);
        assert!(code != exit::OK, "{extra:?}: {out}{err}");
        assert!(err.contains(want), "{extra:?}: {err}");
    }
    assert!(!key_path.exists(), "no key is written on a bad request");
}

#[test]
fn enroll_reads_the_token_from_a_file() {
    let (base, seen) = enroll_server(200, ENROLLED);
    let dir = tempfile::tempdir().unwrap();
    let token_file = dir.path().join("token");
    fs::write(&token_file, format!("{JOIN_TOKEN}\n")).unwrap();
    let key_path = dir.path().join("machine.key");
    let (code, out, err) = agentd(&[
        "enroll",
        "--fleet-url",
        &base,
        "--machine",
        MACHINE,
        "--join-token-file",
        &token_file.display().to_string(),
        "--key-path",
        &key_path.display().to_string(),
    ]);
    assert_eq!(code, exit::OK, "{out}{err}");
    let sent = seen.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].join_token, JOIN_TOKEN);
}

#[test]
fn pass_bootstrap_enrolls_saves_the_key_and_removes_user_data() {
    let (base, seen) = enroll_server(200, ENROLLED);
    let dir = tempfile::tempdir().unwrap();
    let user_data = dir.path().join("user_data.json");
    let text = serde_json::to_vec(&pass_user_data(&base)).unwrap();
    fs::write(&user_data, text).unwrap();
    let key_path = dir.path().join("machine.key");
    let (code, out, err) = agentd(&[
        "pass-bootstrap",
        "--user-data",
        &user_data.display().to_string(),
        "--key-path",
        &key_path.display().to_string(),
    ]);
    assert_eq!(code, exit::OK, "{out}{err}");
    assert_eq!(err, "");
    assert!(out.contains("enrolled example-machine (agent)"), "{out}");
    assert!(!out.contains(JOIN_TOKEN), "{out}");
    assert!(!user_data.exists(), "user_data is removed after enrollment");
    let perms = fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(perms, 0o600);
    let key = MachineKey::load(&key_path).unwrap();
    let sent = seen.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].machine, MACHINE);
    assert_eq!(sent[0].join_token, JOIN_TOKEN);
    assert_eq!(sent[0].public_key, key.public_key_hex());
}

#[test]
fn pass_bootstrap_reports_missing_user_data() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("absent.json");
    let key_path = dir.path().join("machine.key");
    let args = PassBootstrap { user_data: missing.clone(), key_path };
    let (mut out, mut err): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    let code = args.run(&mut out, &mut err);
    assert_eq!(code, exit::ERROR);
    let err = String::from_utf8(err).unwrap();
    assert!(err.contains(&missing.display().to_string()), "{err}");
}

#[test]
fn a_daemon_with_a_missing_or_bad_machine_key_exits_nonzero() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let missing = dir.path().join("absent.key");
    let (code, _, err) = agentd(&[
        "--data",
        &data.display().to_string(),
        "--machine-key",
        &missing.display().to_string(),
    ]);
    assert_eq!(code, exit::ERROR, "{err}");
    assert!(err.contains("--machine-key"), "{err}");
    assert!(err.contains("absent.key"), "{err}");
    let garbage = dir.path().join("garbage.key");
    fs::write(&garbage, b"not a key").unwrap();
    fs::set_permissions(&garbage, fs::Permissions::from_mode(0o600)).unwrap();
    let (code, _, err) = agentd(&[
        "--data",
        &data.display().to_string(),
        "--machine-key",
        &garbage.display().to_string(),
    ]);
    assert_eq!(code, exit::ERROR, "{err}");
    assert!(err.contains("--machine-key"), "{err}");
    let wide = dir.path().join("wide.key");
    MachineKey::generate().unwrap().save_0600(&wide).unwrap();
    fs::set_permissions(&wide, fs::Permissions::from_mode(0o644)).unwrap();
    let (code, _, err) = agentd(&[
        "--data",
        &data.display().to_string(),
        "--machine-key",
        &wide.display().to_string(),
    ]);
    assert_eq!(code, exit::ERROR, "{err}");
    assert!(err.contains("0600"), "{err}");
}

#[test]
fn machine_args_load_signs_only_when_a_key_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("machine.key");
    MachineKey::generate().unwrap().save_0600(&key_path).unwrap();
    let none = MachineArgs::default().load(Arc::new(FakeClock::default())).unwrap();
    assert!(none.is_none());
    let args =
        MachineArgs { machine_key: Some(key_path.clone()), machine_name: Some(MACHINE.into()) };
    let signer = args.load(Arc::new(FakeClock::default())).unwrap().unwrap();
    assert_eq!(signer.machine(), MACHINE);
    let bad = MachineArgs { machine_key: Some(key_path), machine_name: Some("bad name".into()) };
    let err = bad.load(Arc::new(FakeClock::default())).unwrap_err();
    assert!(err.contains("--machine-name"), "{err}");
}

/// Whether `signature_hex` verifies over `canonical` with `key`'s public key.
fn verifies(key: &MachineKey, canonical: &str, signature_hex: &str) -> bool {
    let public_key = hex_decode(&key.public_key_hex()).unwrap();
    let signature = hex_decode(signature_hex).unwrap();
    UnparsedPublicKey::new(&ED25519, public_key.as_slice())
        .verify(canonical.as_bytes(), &signature)
        .is_ok()
}

/// Checks the five `X-Daffy-*` headers of a signed `GET` to `path_and_query`.
fn assert_signed_get(key: &MachineKey, path_and_query: &str, headers: &HeaderMap) {
    let get = |name: &str| headers.get(name).unwrap().to_str().unwrap().to_owned();
    assert_eq!(get(HDR_MACHINE), MACHINE);
    let timestamp: i64 = get(HDR_TIMESTAMP).parse().unwrap();
    let nonce = get(HDR_NONCE);
    let digest = get(HDR_BODY_SHA256);
    let signature = get(HDR_SIGNATURE);
    assert_eq!(nonce.len(), 32);
    assert_eq!(digest, sha256_hex(b""));
    assert_eq!(signature.len(), 128);
    let canonical = canonical_string("GET", path_and_query, MACHINE, timestamp, &nonce, &digest);
    assert!(verifies(key, &canonical, &signature), "signature does not verify");
}

#[test]
fn signed_get_checks_its_flags_before_any_request() {
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("machine.key");
    MachineKey::generate().unwrap().save_0600(&key_path).unwrap();
    let key = key_path.display().to_string();
    let url = "http://127.0.0.1:1/v1/definition?after=0&wait=0";
    let (code, _, err) = agentd(&["signed-get", "--url", url]);
    assert_eq!(code, exit::USAGE, "{err}");
    assert!(err.contains("--machine-key"), "{err}");
    let (code, _, err) =
        agentd(&["signed-get", "--machine-key", &key, "--url", "ftp://127.0.0.1:1/v1/x"]);
    assert_eq!(code, exit::USAGE, "{err}");
    assert!(err.contains("--url"), "{err}");
    let (code, _, err) =
        agentd(&["signed-get", "--machine-key", &key, "--max-time", "0", "--url", url]);
    assert_eq!(code, exit::USAGE, "{err}");
    assert!(err.contains("--max-time"), "{err}");
}

#[test]
fn signed_get_signs_a_get_with_query_and_writes_the_output_file() {
    let body = r#"{"text":"definition for example-machine"}"#;
    let (base, seen) = get_server(200, body);
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("machine.key");
    let key = MachineKey::generate().unwrap();
    key.save_0600(&key_path).unwrap();
    let file_path = dir.path().join("definition.json");
    let url = format!("{base}/v1/definition?after=0&wait=0");
    let (code, out, err) = agentd(&[
        "signed-get",
        "--machine-key",
        &key_path.display().to_string(),
        "--machine-name",
        MACHINE,
        "--url",
        &url,
        "-o",
        &file_path.display().to_string(),
    ]);
    assert_eq!(code, exit::OK, "{out}{err}");
    assert_eq!(err, "");
    assert_eq!(out, "");
    assert_eq!(fs::read_to_string(&file_path).unwrap(), body);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "/v1/definition?after=0&wait=0");
    assert_signed_get(&key, "/v1/definition?after=0&wait=0", &seen[0].1);
}

#[test]
fn signed_get_writes_the_body_to_stdout_without_output() {
    let (base, seen) = get_server(200, "definition-bytes");
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("machine.key");
    let key = MachineKey::generate().unwrap();
    key.save_0600(&key_path).unwrap();
    let url = format!("{base}/v1/definition?after=0&wait=0");
    let (code, out, err) = agentd(&[
        "signed-get",
        "--machine-key",
        &key_path.display().to_string(),
        "--machine-name",
        MACHINE,
        "--url",
        &url,
    ]);
    assert_eq!(code, exit::OK, "{out}{err}");
    assert_eq!(err, "");
    assert_eq!(out, "definition-bytes");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_signed_get(&key, "/v1/definition?after=0&wait=0", &seen[0].1);
}

#[test]
fn signed_get_reports_a_non_200_and_leaves_output_untouched() {
    let body = "unauthorized: signature does not verify";
    let (base, _) = get_server(401, body);
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("machine.key");
    MachineKey::generate().unwrap().save_0600(&key_path).unwrap();
    let key = key_path.display().to_string();
    let url = format!("{base}/v1/definition?after=0&wait=0");
    let existing = dir.path().join("existing.json");
    fs::write(&existing, "keep-me").unwrap();
    let (code, out, err) = agentd(&[
        "signed-get",
        "--machine-key",
        &key,
        "--machine-name",
        MACHINE,
        "--url",
        &url,
        "-o",
        &existing.display().to_string(),
    ]);
    assert_eq!(code, exit::ERROR, "{out}{err}");
    assert_eq!(out, "");
    assert!(err.contains("401"), "{err}");
    assert!(err.contains(body), "{err}");
    assert!(err.contains(&url), "{err}");
    assert_eq!(fs::read_to_string(&existing).unwrap(), "keep-me");
    let fresh = dir.path().join("fresh.json");
    let (code, _, _) = agentd(&[
        "signed-get",
        "--machine-key",
        &key,
        "--machine-name",
        MACHINE,
        "--url",
        &url,
        "-o",
        &fresh.display().to_string(),
    ]);
    assert_eq!(code, exit::ERROR);
    assert!(!fresh.exists(), "a failed fetch creates no output file");
}
