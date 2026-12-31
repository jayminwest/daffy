//! Tests of [`super`] (`agentd enroll`, `agentd pass-bootstrap`,
//! `--machine-key`): a local axum mock of fleetd's `:8081` `/v1/enroll`.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use daffy_core::FakeClock;
use daffy_core::fleet::machines::{EnrollRequest, hex_encode};
use daffy_core::fleet::vm_driver::PassUserData;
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
    (format!("http://{addr}"), seen)
}

/// Runs `agentd` with `args`: its code, stdout and stderr.
fn agentd(args: &[&str]) -> (u8, String, String) {
    let argv: Vec<String> = std::iter::once("agentd".to_owned())
        .chain(args.iter().map(|a| (*a).to_owned()))
        .collect();
    let (mut out, mut err): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    let code = crate::run(argv, None, &mut out, &mut err);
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
    assert!(err.is_empty(), "{err}");
    assert!(out.contains("enrolled example-machine (agent)"), "{out}");
    assert!(out.contains(&key_path.display().to_string()), "{out}");
    assert!(!out.contains(JOIN_TOKEN), "{out}");
    let bytes = fs::read(&key_path).unwrap();
    let pkcs8_hex = hex_encode(&bytes);
    assert!(!out.contains(&pkcs8_hex[..32]), "{out}");
    let mode = fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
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
    assert_eq!(code, exit::ERROR, "{out}{err}");
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("invalid_token"), "{err}");
    assert!(err.contains("join token is not valid for this machine"), "{err}");
    assert!(!err.contains(JOIN_TOKEN), "{err}");
}

#[test]
fn enroll_checks_the_token_flags_before_anything_runs() {
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("machine.key");
    let key = key_path.display().to_string();
    let base = "http://127.0.0.1:1";
    let run = |extra: &[&str]| {
        let mut args = vec![
            "enroll",
            "--fleet-url",
            base,
            "--machine",
            MACHINE,
            "--key-path",
            key.as_str(),
        ];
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
    assert!(err.is_empty(), "{err}");
    assert!(out.contains("enrolled example-machine (agent)"), "{out}");
    assert!(!out.contains(JOIN_TOKEN), "{out}");
    assert!(!user_data.exists(), "user_data is removed after enrollment");
    let mode = fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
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
