//! A fake fleetd chat API and inbound queue (`fleetd/chat.md`,
//! `agentd/channels/web.md`, "Tests"). No chat credential anywhere: the
//! adapter's calls are the VM's.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

/// The body the fake proxy answers with when it cannot reach fleetd.
pub const PROXY_BODY: &str = "integration service unreachable (trace 7f3a)";

/// Serves `app` on a free port of `rt`.
fn serve(rt: &tokio::runtime::Runtime, app: Router) -> String {
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap();
    rt.spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// One stored blob: its bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct Stored {
    pub bytes: Vec<u8>,
}

/// One `POST /v1/chat/blob`.
#[derive(Debug, Clone, PartialEq)]
pub struct Upload {
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// One `POST /v1/chat/send` that committed.
#[derive(Debug, Clone, PartialEq)]
pub struct Sent {
    pub id: i64,
    pub conv: String,
    pub thread: Option<i64>,
    pub text: String,
    pub blobs: Vec<String>,
    pub key: String,
}

#[derive(Debug, Default)]
#[expect(clippy::struct_excessive_bools, reason = "one switch per failure the fake answers")]
pub struct ChatState {
    pub next_item: i64,
    pub items: Vec<Value>,
    pub agents: BTreeMap<String, String>,
    /// Acks that arrived: the ids of each.
    pub acks: Vec<Vec<i64>>,
    /// Acks are lost on the way (agentd killed before the receipt).
    pub lose_acks: bool,
    /// Every poll gets a 500.
    pub failing: bool,
    /// Every poll gets a 503 from the exe.dev integration proxy, with this
    /// body.
    pub proxy: Option<String>,
    /// Every ack gets a 503 from the exe.dev integration proxy.
    pub proxy_acks: bool,
    /// Every call gets a plain 404: no `fleetd` integration for this VM.
    pub missing: bool,
    /// Sends that get a 429 first.
    pub limited: u32,
    /// Every send gets a 503 from the exe.dev integration proxy.
    pub proxy_send: bool,
    /// Send calls that reached the chat API (not a 429 or a proxy answer).
    pub send_calls: usize,
    pub next_msg: i64,
    /// The messages that committed, in order.
    pub messages: Vec<Sent>,
    /// Every blob upload, in order.
    pub uploads: Vec<Upload>,
    /// Hash → the stored blob.
    pub blobs: BTreeMap<String, Stored>,
    /// Room → its member agents. `daffy` has `pm`; `ops` does not.
    pub rooms: BTreeMap<String, Vec<String>>,
}

#[derive(Clone)]
pub struct FakeChat(pub Arc<Mutex<ChatState>>);

impl Default for FakeChat {
    fn default() -> Self {
        let rooms = BTreeMap::from([
            ("daffy".to_owned(), vec!["pm".to_owned(), "ci".to_owned()]),
            ("ops".to_owned(), vec!["ci".to_owned()]),
        ]);
        Self(Arc::new(Mutex::new(ChatState { rooms, ..ChatState::default() })))
    }
}

fn text(header: &HeaderMap, name: &str) -> Option<String> {
    header.get(name).and_then(|v| v.to_str().ok()).map(str::to_owned)
}

async fn poll(State(q): State<FakeChat>) -> Response {
    {
        let st = q.0.lock().unwrap();
        if st.missing {
            return (StatusCode::NOT_FOUND, "no integration").into_response();
        }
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

async fn ack(State(q): State<FakeChat>, Json(body): Json<Value>) -> Response {
    let ids: Vec<i64> = serde_json::from_value(body["ids"].clone()).unwrap();
    let mut st = q.0.lock().unwrap();
    if st.proxy_acks {
        return (StatusCode::SERVICE_UNAVAILABLE, "integration service unreachable")
            .into_response();
    }
    if !st.lose_acks {
        st.items.retain(|i| !ids.contains(&i["id"].as_i64().unwrap()));
    }
    st.acks.push(ids.clone());
    Json(json!({"acked": ids.len()})).into_response()
}

fn refuse(status: StatusCode, error: String, code: &str, hint: String) -> Response {
    (status, Json(json!({"error": error, "code": code, "hint": hint}))).into_response()
}

async fn send(State(q): State<FakeChat>, Json(body): Json<Value>) -> Response {
    let mut st = q.0.lock().unwrap();
    if st.missing {
        return (StatusCode::NOT_FOUND, "no integration").into_response();
    }
    if st.limited > 0 {
        st.limited -= 1;
        return (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "0")], "").into_response();
    }
    if st.proxy_send {
        return (StatusCode::SERVICE_UNAVAILABLE, PROXY_BODY).into_response();
    }
    st.send_calls += 1;
    let key = body["key"].as_str().unwrap_or_default().to_owned();
    if let Some(s) = st.messages.iter().find(|m| m.key == key) {
        return Json(json!({"id": s.id, "conv": s.conv})).into_response();
    }
    let place = &body["place"];
    let conv = place["conv"].as_str().unwrap_or_default().to_owned();
    let thread = place["thread"].as_i64();
    if let Some(room) = conv.strip_prefix("room/") {
        let Some(members) = st.rooms.get(room).cloned() else {
            let rooms: Vec<&str> = st.rooms.keys().map(String::as_str).collect();
            let hint = format!("rooms: {}", rooms.join(", "));
            let error = format!("there is no room {room}.");
            return refuse(StatusCode::NOT_FOUND, error, "unknown_room", hint);
        };
        if !members.iter().any(|m| m == "pm") {
            let allowed: Vec<&str> = st
                .rooms
                .iter()
                .filter(|(_, ms)| ms.iter().any(|m| m == "pm"))
                .map(|(r, _)| r.as_str())
                .collect();
            let hint = format!("the rooms it may post to: {}", allowed.join(", "));
            let error = format!("the agent is not a member of {conv}.");
            return refuse(StatusCode::FORBIDDEN, error, "address_not_allowed", hint);
        }
    }
    st.next_msg += 1;
    let id = st.next_msg;
    let blobs: Vec<String> = body["blobs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b.as_str().map(str::to_owned))
        .collect();
    let text = body["text"].as_str().unwrap_or_default().to_owned();
    st.messages.push(Sent { id, conv: conv.clone(), thread, text, blobs, key });
    Json(json!({"id": id, "conv": conv})).into_response()
}

async fn verify(State(q): State<FakeChat>, Json(body): Json<Value>) -> Response {
    let st = q.0.lock().unwrap();
    if st.missing {
        return (StatusCode::NOT_FOUND, "no integration").into_response();
    }
    let key = body["key"].as_str().unwrap_or_default();
    match st.messages.iter().find(|m| m.key == key) {
        Some(m) => Json(json!({"happened": true, "id": m.id})).into_response(),
        None => Json(json!({"happened": false})).into_response(),
    }
}

async fn upload(State(q): State<FakeChat>, headers: HeaderMap, body: Bytes) -> Response {
    let mut st = q.0.lock().unwrap();
    if st.missing {
        return (StatusCode::NOT_FOUND, "no integration").into_response();
    }
    let name = text(&headers, "x-daffy-filename").unwrap_or_else(|| "attachment".to_owned());
    let mime =
        text(&headers, "content-type").unwrap_or_else(|| "application/octet-stream".to_owned());
    let bytes = body.to_vec();
    let hash = daffy_core::Hash::of(&bytes).hex().to_owned();
    let len = bytes.len();
    st.uploads.push(Upload { name: name.clone(), mime: mime.clone(), bytes: bytes.clone() });
    st.blobs.insert(hash.clone(), Stored { bytes });
    Json(json!({"hash": hash, "name": name, "mime": mime, "bytes": len})).into_response()
}

async fn blob(State(q): State<FakeChat>, Path(hash): Path<String>) -> Response {
    let st = q.0.lock().unwrap();
    if st.missing {
        return (StatusCode::NOT_FOUND, "no integration").into_response();
    }
    match st.blobs.get(&hash) {
        Some(b) => Bytes::from(b.bytes.clone()).into_response(),
        None => {
            let error = format!("no such attachment: {hash}.");
            (StatusCode::NOT_FOUND, Json(json!({"error": error, "code": "not_found"})))
                .into_response()
        }
    }
}

impl FakeChat {
    pub fn start(rt: &tokio::runtime::Runtime) -> (Self, String) {
        let q = Self::default();
        let app = Router::new()
            .route("/v1/inbound", get(poll))
            .route("/v1/inbound/ack", post(ack))
            .route("/v1/chat/send", post(send))
            .route("/v1/chat/verify", post(verify))
            .route("/v1/chat/blob", post(upload))
            .route("/v1/chat/blob/{hash}", get(blob))
            .with_state(q.clone());
        (q.clone(), serve(rt, app))
    }

    /// Queues `event` of `family`; returns its row id.
    pub fn push(&self, family: &str, event: &Value) -> i64 {
        let mut st = self.0.lock().unwrap();
        st.next_item += 1;
        let id = st.next_item;
        st.items.push(json!({"id": id, "family": family, "event": event}));
        id
    }

    /// Stores a blob and returns its hash.
    pub fn put_blob(&self, bytes: &[u8]) -> String {
        let hash = daffy_core::Hash::of(bytes).hex().to_owned();
        self.0.lock().unwrap().blobs.insert(hash.clone(), Stored { bytes: bytes.to_vec() });
        hash
    }

    pub fn messages(&self) -> Vec<Sent> {
        self.0.lock().unwrap().messages.clone()
    }

    pub fn uploads(&self) -> Vec<Upload> {
        self.0.lock().unwrap().uploads.clone()
    }

    pub fn send_calls(&self) -> usize {
        self.0.lock().unwrap().send_calls
    }
}
