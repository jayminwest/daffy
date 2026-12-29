//! A fake Slack Web API (as the `slack-<agent>` integration serves it) and
//! a fake fleetd inbound queue. No token anywhere: the edge adds it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Form, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

pub const OPERATOR: &str = "U0123";
pub const BOT: &str = "UBOT";
/// The first `ts` of a post: after the fake clock's start.
const FIRST_TS: i64 = 1_767_225_600;

/// Serves `app` on a free port of `rt`.
pub fn serve(rt: &tokio::runtime::Runtime, app: Router) -> String {
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();
    rt.spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Post {
    pub channel: String,
    pub thread_ts: Option<String>,
    pub text: String,
    pub ts: String,
    pub metadata: Value,
}

/// One `files.completeUploadExternal`.
#[derive(Debug, Clone, PartialEq)]
pub struct Share {
    pub channel: String,
    pub thread_ts: Option<String>,
    /// (file id, title) of each file.
    pub files: Vec<(String, String)>,
    pub initial_comment: Option<String>,
}

#[derive(Debug, Default)]
pub struct SlackState {
    /// Conversation id → (name, members).
    pub conversations: BTreeMap<String, (String, Vec<String>)>,
    pub users: BTreeMap<String, String>,
    pub posts: Vec<Post>,
    /// Every call: 404, as the edge answers with no integration.
    pub missing: bool,
    /// Calls of `chat.postMessage` that get a 429 first.
    pub limited: u32,
    /// `files.getUploadURLExternal` answers `missing_scope`: an app made
    /// before `files:write`.
    pub scopeless: bool,
    /// Upload POSTs that get a 429 first.
    pub limited_uploads: u32,
    /// The fake's own URL: each `upload_url` is `<base>/upload/<file id>`.
    pub base: String,
    /// File id → (filename, the length it gave, the bytes uploaded).
    pub files: BTreeMap<String, (String, usize, Option<Vec<u8>>)>,
    /// Every `files.completeUploadExternal`, in order.
    pub shares: Vec<Share>,
}

#[derive(Clone)]
pub struct FakeSlack(pub Arc<Mutex<SlackState>>);

fn ok(mut v: Value) -> Response {
    v["ok"] = true.into();
    Json(v).into_response()
}

fn fail(error: &str) -> Response {
    Json(json!({"ok": false, "error": error})).into_response()
}

async fn api(
    State(s): State<FakeSlack>,
    Path(method): Path<String>,
    Form(f): Form<BTreeMap<String, String>>,
) -> Response {
    let mut st = s.0.lock().unwrap();
    if st.missing {
        return (StatusCode::NOT_FOUND, "no integration").into_response();
    }
    let arg = |k: &str| f.get(k).cloned().unwrap_or_default();
    match method.as_str() {
        "auth.test" => ok(json!({"user_id": BOT, "user": "pm"})),
        "users.info" => match st.users.get(&arg("user")) {
            Some(n) => ok(json!({"user": {"profile": {"display_name": n}}})),
            None => fail("user_not_found"),
        },
        "conversations.list" => {
            let all: Vec<Value> = st
                .conversations
                .iter()
                .map(|(id, (name, _))| json!({"id": id, "name": name}))
                .collect();
            ok(json!({"channels": all}))
        }
        "conversations.open" => {
            let user = arg("users");
            let id = format!("D{user}");
            st.conversations.entry(id.clone()).or_insert((String::new(), vec![user, BOT.into()]));
            ok(json!({"channel": {"id": id}}))
        }
        "conversations.members" => match st.conversations.get(&arg("channel")) {
            Some((_, m)) => ok(json!({"members": m})),
            None => fail("channel_not_found"),
        },
        "chat.postMessage" => post_message(&mut st, &arg),
        "files.getUploadURLExternal" => {
            if st.scopeless {
                return fail("missing_scope");
            }
            let id = format!("F{}", st.files.len() + 1);
            let length: usize = arg("length").parse().unwrap_or_default();
            st.files.insert(id.clone(), (arg("filename"), length, None));
            ok(json!({"upload_url": format!("{}/upload/{id}", st.base), "file_id": id}))
        }
        "files.completeUploadExternal" => complete_upload(&mut st, &arg),
        "conversations.history" | "conversations.replies" => {
            let (channel, thread) = (arg("channel"), f.get("ts").cloned());
            let oldest: f64 = arg("oldest").parse().unwrap_or(0.0);
            let messages: Vec<Value> = st
                .posts
                .iter()
                .filter(|p| p.channel == channel && p.ts.parse::<f64>().unwrap() >= oldest)
                .filter(|p| thread.is_none() || p.thread_ts == thread)
                .filter(|p| thread.is_some() || p.thread_ts.is_none())
                .map(|p| json!({"ts": p.ts, "text": p.text, "metadata": p.metadata}))
                .collect();
            ok(json!({"messages": messages}))
        }
        _ => fail("unknown_method"),
    }
}

fn complete_upload(st: &mut SlackState, arg: &dyn Fn(&str) -> String) -> Response {
    let channel = arg("channel_id");
    if !st.conversations.get(&channel).is_some_and(|(_, m)| m.iter().any(|m| m == BOT)) {
        return fail("not_in_channel");
    }
    let listed: Vec<Value> = serde_json::from_str(&arg("files")).unwrap_or_default();
    let mut files = Vec::new();
    for f in &listed {
        let id = f["id"].as_str().unwrap_or_default().to_owned();
        match st.files.get(&id) {
            Some((_, length, Some(bytes))) if bytes.len() == *length => {}
            _ => return fail("file_not_found"),
        }
        files.push((id, f["title"].as_str().unwrap_or_default().to_owned()));
    }
    let comment = Some(arg("initial_comment")).filter(|c| !c.is_empty());
    let thread_ts = Some(arg("thread_ts")).filter(|t| !t.is_empty());
    st.shares.push(Share { channel, thread_ts, files, initial_comment: comment });
    ok(json!({"files": listed}))
}

/// `POST /upload/<file id>`: the bytes of a file, as Slack's upload host
/// takes them. No token: the URL is the grant.
async fn upload(State(s): State<FakeSlack>, Path(id): Path<String>, body: Bytes) -> Response {
    let mut st = s.0.lock().unwrap();
    if st.limited_uploads > 0 {
        st.limited_uploads -= 1;
        return (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "0")], "").into_response();
    }
    match st.files.get_mut(&id) {
        Some((_, _, bytes)) => {
            *bytes = Some(body.to_vec());
            (StatusCode::OK, format!("OK - {}", body.len())).into_response()
        }
        None => (StatusCode::NOT_FOUND, "no such upload").into_response(),
    }
}

fn post_message(st: &mut SlackState, arg: &dyn Fn(&str) -> String) -> Response {
    if st.limited > 0 {
        st.limited -= 1;
        return (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "0")], "").into_response();
    }
    let channel = arg("channel");
    let Some((_, members)) = st.conversations.get(&channel) else {
        return fail("channel_not_found");
    };
    if !members.iter().any(|m| m == BOT) {
        return fail("not_in_channel");
    }
    let ts = format!("{}.000100", FIRST_TS + i64::try_from(st.posts.len()).unwrap());
    let thread = Some(arg("thread_ts")).filter(|t| !t.is_empty());
    let metadata = serde_json::from_str(&arg("metadata")).unwrap_or_default();
    st.posts.push(Post {
        channel: channel.clone(),
        thread_ts: thread,
        text: arg("text"),
        ts: ts.clone(),
        metadata,
    });
    ok(json!({"channel": channel, "ts": ts}))
}

impl FakeSlack {
    /// `#daffy` (C1) has the operator; `#quiet` (C2) does not; the bot is
    /// not in `#closed` (C3).
    pub fn start(rt: &tokio::runtime::Runtime) -> (Self, String) {
        let mut st = SlackState::default();
        let conv = |name: &str, members: &[&str]| {
            (name.to_owned(), members.iter().map(|m| (*m).to_owned()).collect())
        };
        st.conversations.insert("C1".into(), conv("daffy", &[OPERATOR, BOT, "U0999"]));
        st.conversations.insert("C2".into(), conv("quiet", &[BOT, "U0999"]));
        st.conversations.insert("C3".into(), conv("closed", &[OPERATOR]));
        st.users.insert(OPERATOR.into(), "Op".into());
        st.users.insert("S1".into(), "Sam".into());
        st.users.insert("U0999".into(), "Other".into());
        let s = Self(Arc::new(Mutex::new(st)));
        let app = Router::new()
            .route("/api/{method}", post(api))
            .route("/upload/{id}", post(upload))
            .with_state(s.clone());
        let url = serve(rt, app);
        s.0.lock().unwrap().base.clone_from(&url);
        (s, url)
    }

    pub fn posts(&self) -> Vec<Post> {
        self.0.lock().unwrap().posts.clone()
    }

    pub fn shares(&self) -> Vec<Share> {
        self.0.lock().unwrap().shares.clone()
    }
}

#[derive(Debug, Default)]
pub struct QueueState {
    pub next: i64,
    pub items: Vec<Value>,
    pub agents: BTreeMap<String, String>,
    /// Acks that arrived: the ids of each.
    pub acks: Vec<Vec<i64>>,
    /// Acks are lost on the way (agentd killed before the receipt).
    pub lose_acks: bool,
    /// Every poll gets a 500.
    pub failing: bool,
    /// Every poll gets a 503 from the exe.dev integration proxy in front of
    /// fleetd, with this body.
    pub proxy: Option<String>,
    /// Every ack gets a 503 from the exe.dev integration proxy in front of
    /// fleetd.
    pub proxy_acks: bool,
}

#[derive(Clone, Default)]
pub struct FakeFleetd(pub Arc<Mutex<QueueState>>);

async fn poll(State(q): State<FakeFleetd>) -> Response {
    {
        let st = q.0.lock().unwrap();
        if st.failing {
            return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
        }
        if let Some(body) = st.proxy.clone() {
            return (StatusCode::SERVICE_UNAVAILABLE, body).into_response();
        }
        if !st.items.is_empty() {
            return Json(json!({"items": st.items, "agents": st.agents})).into_response();
        }
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    StatusCode::NO_CONTENT.into_response()
}

async fn ack(State(q): State<FakeFleetd>, Json(body): Json<Value>) -> Response {
    let ids: Vec<i64> = serde_json::from_value(body["ids"].clone()).unwrap();
    let mut st = q.0.lock().unwrap();
    if st.proxy_acks {
        let reason = "integration service unreachable";
        return (StatusCode::SERVICE_UNAVAILABLE, reason).into_response();
    }
    if !st.lose_acks {
        st.items.retain(|i| !ids.contains(&i["id"].as_i64().unwrap()));
    }
    st.acks.push(ids.clone());
    Json(json!({"acked": ids.len()})).into_response()
}

impl FakeFleetd {
    pub fn start(rt: &tokio::runtime::Runtime) -> (Self, String) {
        let q = Self::default();
        let app = Router::new()
            .route("/v1/inbound", get(poll))
            .route("/v1/inbound/ack", post(ack))
            .with_state(q.clone());
        (q.clone(), serve(rt, app))
    }

    /// Queues `event` (with `addressed`); returns its row id.
    pub fn push(&self, event: &Value) -> i64 {
        self.push_as("slack", event)
    }

    /// Queues `event` of `family`; returns its row id.
    pub fn push_as(&self, family: &str, event: &Value) -> i64 {
        let mut st = self.0.lock().unwrap();
        st.next += 1;
        let id = st.next;
        st.items.push(json!({"id": id, "family": family, "event": event}));
        id
    }
}
