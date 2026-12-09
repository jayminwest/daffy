//! A fake Slack (`tooling.tokens.rotate`, `apps.manifest.*`, the
//! authorize page, `oauth.v2.access`) and a fake `daffy-exe-api` (`/exec`).
//! Every token here is made up; nothing reaches a network.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::{Form, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

/// Serves `app` on a free local port.
pub async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

#[derive(Default)]
pub struct SlackState {
    /// The refresh token the next rotation accepts.
    pub refresh: String,
    /// Rotations so far.
    pub rotations: u32,
    /// The `request_url` of each created app, in order.
    pub apps: Vec<String>,
    /// The challenge answers fleetd gave during `apps.manifest.create`.
    pub challenges: Vec<String>,
    /// Each app's manifest as Slack has it: app `n` at `n - 1`.
    pub manifests: Vec<Value>,
    /// The `apps.manifest.update` calls so far.
    pub updates: u32,
}

#[derive(Clone, Default)]
pub struct FakeSlack(pub Arc<Mutex<SlackState>>);

/// App `n` (from 1): its ids and secrets, as the fake makes them.
pub fn client_id(n: usize) -> String {
    format!("CL{n}")
}
pub fn signing_secret(n: usize) -> String {
    format!("fake-signing-{n}")
}
pub fn bot(n: usize) -> String {
    format!("UBOT{n}")
}
pub fn bot_token(n: usize) -> String {
    format!("xoxb-fake-{n}")
}

fn number(client_id: &str) -> usize {
    client_id.trim_start_matches("CL").parse().unwrap_or(0)
}

fn fail(error: &str) -> Response {
    Json(json!({"ok": false, "error": error})).into_response()
}

async fn rotate(State(s): State<FakeSlack>, Form(f): Form<Vec<(String, String)>>) -> Response {
    let given = f.iter().find(|(k, _)| k == "refresh_token").map(|(_, v)| v.clone());
    let mut st = s.0.lock().unwrap();
    if given.as_deref() != Some(st.refresh.as_str()) {
        return fail("invalid_refresh_token");
    }
    st.rotations += 1;
    st.refresh = format!("fake-refresh-{}", st.rotations);
    Json(json!({"ok": true, "token": format!("fake-config-{}", st.rotations), "refresh_token": st.refresh}))
        .into_response()
}

async fn create(State(s): State<FakeSlack>, Form(f): Form<Vec<(String, String)>>) -> Response {
    let manifest = f.iter().find(|(k, _)| k == "manifest").map(|(_, v)| v.clone());
    let manifest: Value = serde_json::from_str(&manifest.unwrap_or_default()).unwrap();
    let url =
        manifest["settings"]["event_subscriptions"]["request_url"].as_str().unwrap().to_owned();
    // Slack checks request_url before it answers, unsigned.
    let answer: Value = reqwest::Client::new()
        .post(&url)
        .body(json!({"type": "url_verification", "challenge": "fake-challenge"}).to_string())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .map(|t| serde_json::from_str(&t).unwrap_or_default())
        .unwrap_or_default();
    let mut st = s.0.lock().unwrap();
    st.challenges.push(answer["challenge"].as_str().unwrap_or_default().to_owned());
    st.apps.push(url);
    st.manifests.push(manifest);
    let n = st.apps.len();
    Json(json!({"ok": true, "app_id": format!("A{n}"), "credentials": {
        "client_id": client_id(n), "client_secret": format!("fake-client-secret-{n}"),
        "signing_secret": signing_secret(n)
    }}))
    .into_response()
}

fn app(f: &[(String, String)]) -> usize {
    let id = f.iter().find(|(k, _)| k == "app_id").map(|(_, v)| v.as_str()).unwrap_or_default();
    id.trim_start_matches('A').parse().unwrap_or(0)
}

async fn export(State(s): State<FakeSlack>, Form(f): Form<Vec<(String, String)>>) -> Response {
    let st = s.0.lock().unwrap();
    match st.manifests.get(app(&f).wrapping_sub(1)) {
        Some(m) => Json(json!({"ok": true, "manifest": m})).into_response(),
        None => fail("app_not_found"),
    }
}

async fn update(State(s): State<FakeSlack>, Form(f): Form<Vec<(String, String)>>) -> Response {
    let manifest = f.iter().find(|(k, _)| k == "manifest").map(|(_, v)| v.clone());
    let manifest: Value = serde_json::from_str(&manifest.unwrap_or_default()).unwrap();
    let mut st = s.0.lock().unwrap();
    let Some(old) = st.manifests.get_mut(app(&f).wrapping_sub(1)) else {
        return fail("app_not_found");
    };
    let scopes = |m: &Value| m["oauth_config"]["scopes"].clone();
    let rescoped = scopes(old) != scopes(&manifest);
    *old = manifest;
    st.updates += 1;
    Json(json!({"ok": true, "permissions_updated": rescoped})).into_response()
}

/// The operator clicks Allow: back to the redirect with a code.
async fn authorize(Query(q): Query<Vec<(String, String)>>) -> Redirect {
    let get = |k: &str| q.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let code = format!("fake-code-{}", get("client_id"));
    Redirect::to(&format!("{}?code={code}&state={}", get("redirect_uri"), get("state")))
}

async fn access(Form(f): Form<Vec<(String, String)>>) -> Response {
    let get = |k: &str| f.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let n = number(&get("client_id"));
    if get("code") != format!("fake-code-{}", get("client_id")) {
        return fail("invalid_code");
    }
    Json(json!({"ok": true, "access_token": bot_token(n), "bot_user_id": bot(n),
                "team": {"id": "T1"}, "authed_user": {"id": "UOP"}}))
    .into_response()
}

impl FakeSlack {
    pub async fn start(refresh: &str) -> (Self, String) {
        let s = Self::default();
        s.0.lock().unwrap().refresh = refresh.to_owned();
        let app = Router::new()
            .route("/api/tooling.tokens.rotate", post(rotate))
            .route("/api/apps.manifest.create", post(create))
            .route("/api/apps.manifest.export", post(export))
            .route("/api/apps.manifest.update", post(update))
            .route("/api/oauth.v2.access", post(access))
            .route("/oauth/v2/authorize", get(authorize))
            .with_state(s.clone());
        let addr = serve(app).await;
        (s, format!("http://{addr}"))
    }
}

#[derive(Default)]
pub struct ExeState {
    /// Commands run, in order.
    pub commands: Vec<String>,
    /// Refuse every command (a token without `integrations add`).
    pub refuse: bool,
}

#[derive(Clone, Default)]
pub struct FakeExe(pub Arc<Mutex<ExeState>>);

async fn exec(State(s): State<FakeExe>, body: String) -> Response {
    let mut st = s.0.lock().unwrap();
    if st.refuse {
        return (StatusCode::FORBIDDEN, "command not allowed by token").into_response();
    }
    st.commands.push(body);
    (StatusCode::OK, "{}").into_response()
}

impl FakeExe {
    pub async fn start() -> (Self, String) {
        let s = Self::default();
        let addr = serve(Router::new().route("/exec", post(exec)).with_state(s.clone())).await;
        (s, format!("http://{addr}"))
    }
}
