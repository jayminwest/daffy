//! A fake GitHub for the App's tests: the App API (it checks each JWT
//! against the test key), the MCP endpoint and git's smart HTTP of `o/r`.
//! Tokens are `ghs_fake<n>`; a revoked one gets 401 everywhere.

use std::collections::HashSet;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use base64::Engine as _;
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use serde_json::json;
use tokio::sync::mpsc;

/// The id of the fake's one installation, on account `o`.
pub const INSTALLATION: u64 = 42;

pub struct Fake {
    /// The test key's public half: each JWT must verify with it.
    pub public: Vec<u8>,
    pub minted: AtomicU32,
    pub revoked: Mutex<HashSet<String>>,
    /// Every mint answers 500 while set.
    pub fail: AtomicBool,
    /// Each mint's body.
    pub mints: Mutex<Vec<serde_json::Value>>,
    /// Each git request's path and query, in order.
    pub git: Mutex<Vec<String>>,
    /// Each push's body, as it came.
    pub pushed: Mutex<Vec<Vec<u8>>>,
    /// The installations `GET /app/installations` answers: login, id.
    pub installs: Mutex<Vec<(String, u64)>>,
    /// `GET /app/installations` answers 500 while set.
    pub installs_fail: AtomicBool,
    /// How many `GET /app/installations` requests it answered.
    pub fetches: AtomicU32,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            public: Vec::new(),
            minted: AtomicU32::new(0),
            revoked: Mutex::default(),
            fail: AtomicBool::new(false),
            mints: Mutex::default(),
            git: Mutex::default(),
            pushed: Mutex::default(),
            installs: Mutex::new(vec![
                ("someone-else".to_owned(), 7),
                ("O".to_owned(), INSTALLATION),
            ]),
            installs_fail: AtomicBool::new(false),
            fetches: AtomicU32::new(0),
        }
    }
}

/// Serves `fake`; its base URL.
pub async fn serve(fake: Arc<Fake>) -> String {
    let app = Router::new()
        .route("/app/installations", get(installations))
        .route("/app/installations/{id}/access_tokens", post(access_tokens))
        .route("/installation/token", delete(revoke))
        .route("/installation/repositories", get(repositories))
        .route("/rate_limit", get(rate_limit))
        .route("/mcp/", post(mcp))
        .route("/o/r.git/info/refs", get(info_refs))
        .route("/o/r.git/git-upload-pack", post(upload_pack))
        .route("/o/r.git/git-receive-pack", post(receive_pack))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// The credential of `h`: a bearer, or the password of Basic auth.
fn credential(h: &HeaderMap) -> String {
    let auth = h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default();
    if let Some(basic) = auth.strip_prefix("Basic ") {
        let pair = base64::engine::general_purpose::STANDARD.decode(basic).unwrap();
        let pair = String::from_utf8(pair).unwrap();
        let (user, password) = pair.split_once(':').unwrap();
        assert_eq!(user, "x-access-token");
        return password.to_owned();
    }
    auth.strip_prefix("Bearer ").unwrap_or_default().to_owned()
}

/// Whether `h` holds a live token of the fake.
fn live(fake: &Fake, h: &HeaderMap) -> bool {
    let token = credential(h);
    token.starts_with("ghs_fake") && !fake.revoked.lock().unwrap().contains(&token)
}

/// Asserts that `h` holds a JWT that verifies with the test key.
fn assert_jwt(fake: &Fake, h: &HeaderMap) {
    let jwt = credential(h);
    let (input, sig) = jwt.rsplit_once('.').unwrap();
    let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(sig).unwrap();
    let key = UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, &fake.public);
    key.verify(input.as_bytes(), &sig).expect("the JWT verifies with the test key");
    assert_eq!(h["accept"], "application/vnd.github+json");
    assert!(h.contains_key("user-agent"), "GitHub needs a User-Agent");
}

async fn installations(State(fake): State<Arc<Fake>>, h: HeaderMap) -> Response {
    assert_jwt(&fake, &h);
    fake.fetches.fetch_add(1, Ordering::SeqCst);
    if fake.installs_fail.load(Ordering::SeqCst) {
        return (StatusCode::INTERNAL_SERVER_ERROR, json!({"message": "boom"}).to_string())
            .into_response();
    }
    let body: Vec<serde_json::Value> = fake
        .installs
        .lock()
        .unwrap()
        .iter()
        .map(|(login, id)| json!({"id": id, "account": {"login": login}}))
        .collect();
    (StatusCode::OK, serde_json::Value::Array(body).to_string()).into_response()
}

async fn access_tokens(State(fake): State<Arc<Fake>>, h: HeaderMap, body: String) -> Response {
    assert_jwt(&fake, &h);
    fake.mints.lock().unwrap().push(serde_json::from_str(&body).unwrap());
    if fake.fail.load(Ordering::SeqCst) {
        return (StatusCode::INTERNAL_SERVER_ERROR, json!({"message": "boom"}).to_string())
            .into_response();
    }
    let n = fake.minted.fetch_add(1, Ordering::SeqCst) + 1;
    let body = json!({"token": format!("ghs_fake{n}"), "expires_at": "2099-01-01T00:00:00Z"});
    (StatusCode::CREATED, body.to_string()).into_response()
}

async fn revoke(State(fake): State<Arc<Fake>>, h: HeaderMap) -> StatusCode {
    if !live(&fake, &h) {
        return StatusCode::UNAUTHORIZED;
    }
    fake.revoked.lock().unwrap().insert(credential(&h));
    StatusCode::NO_CONTENT
}

async fn repositories(State(fake): State<Arc<Fake>>, h: HeaderMap) -> StatusCode {
    if live(&fake, &h) { StatusCode::OK } else { StatusCode::UNAUTHORIZED }
}

async fn rate_limit(State(fake): State<Arc<Fake>>, h: HeaderMap) -> Response {
    if !live(&fake, &h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let headers = [("x-ratelimit-limit", "5000"), ("x-ratelimit-remaining", "4999")];
    (StatusCode::OK, headers, "{}").into_response()
}

async fn mcp(State(fake): State<Arc<Fake>>, h: HeaderMap, body: String) -> StatusCode {
    let rpc: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(rpc["method"], "initialize");
    if live(&fake, &h) { StatusCode::OK } else { StatusCode::UNAUTHORIZED }
}

/// `info/refs` of `o/r`: the service line, a flush, one ref, a flush.
pub const REFS: &[u8] = b"001e# service=git-upload-pack\n0000\
    003d0123456789abcdef0123456789abcdef01234567 refs/heads/main\n0000";

async fn info_refs(State(fake): State<Arc<Fake>>, uri: Uri, h: HeaderMap) -> Response {
    fake.git.lock().unwrap().push(uri.to_string());
    if !live(&fake, &h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    (StatusCode::OK, [("www-authenticate", "Basic"), ("x-github-request-id", "1")], REFS)
        .into_response()
}

/// A push: the body as it came, and a report that `refs/heads/agent/x` is ok.
async fn receive_pack(State(fake): State<Arc<Fake>>, h: HeaderMap, body: Bytes) -> Response {
    fake.git.lock().unwrap().push("/o/r.git/git-receive-pack".into());
    if !live(&fake, &h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    fake.pushed.lock().unwrap().push(body.to_vec());
    let report: &'static [u8] = b"000eunpack ok\n001aok refs/heads/agent/x\n0000";
    let headers = [("content-type", "application/x-git-receive-pack-result")];
    (StatusCode::OK, headers, report).into_response()
}

/// A pack in two parts, 200 ms apart: the check revokes in between.
async fn upload_pack(State(fake): State<Arc<Fake>>, h: HeaderMap, body: String) -> Response {
    if !live(&fake, &h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    assert_eq!(body, "0032want 0123456789abcdef0123456789abcdef01234567\n00000009done\n");
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        tx.send(Ok(Bytes::from_static(b"0008NAK\n"))).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        tx.send(Ok(Bytes::from(vec![b'P'; 1000]))).await.unwrap();
    });
    (StatusCode::OK, Body::from_stream(Chunks(rx))).into_response()
}

struct Chunks(mpsc::Receiver<io::Result<Bytes>>);

impl futures_core::Stream for Chunks {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}
