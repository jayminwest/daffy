//! The chat feature through fleetd's real ports and socket
//! (`fleetd/chat.md`): an agent's send, its verify and its attachments; the
//! operator's HTTP API; and the control socket's ops. `api` holds the
//! operator's routes, `blobs` the attachments.

mod api;
mod blobs;
mod pages;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use daffy_core::fleet::SOURCE_VM;
use serde_json::{Value, json};

use super::{OPERATOR, add_agent, options};
use crate::{Feature, Fleetd, features};

/// The dashboard's origin: the only one a write may come from
/// (`fleetd/auth.md`, "Writes").
pub(super) const DASH: &str = "https://fleet.exe.xyz:8000";

/// The features of these tests: the tables chat needs, the queue it
/// delivers through, and the supervision tables the dashboard's 404 page
/// counts from.
const FEATURES: &[Feature] = &[
    features::base::FEATURE,
    features::definitions::FEATURE,
    super::SUPERVISION_TABLES,
    features::inbound::FEATURE,
    features::chat::FEATURE,
    features::dashboard::FEATURE,
];

/// fleetd with the chat feature, and agents `pm` and `ci`. `ro-user` is a
/// read-only operator.
pub(super) async fn fleetd(dir: &Path) -> Fleetd {
    let mut o = options(dir, &Arc::default(), FEATURES);
    o.settings.operators = daffy_core::fleet::auth::Operators::full([OPERATOR]);
    o.settings.operators.add("ro-user ro").unwrap();
    let fleetd = crate::start(o).await.unwrap();
    add_agent(&fleetd, "pm").await;
    add_agent(&fleetd, "ci").await;
    fleetd
}

/// One answer, whatever it holds.
pub(super) struct Reply {
    pub status: u16,
    pub headers: reqwest::header::HeaderMap,
    pub body: Vec<u8>,
}

impl Reply {
    /// The body as JSON; `null` when it is not JSON.
    pub(super) fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    /// The body as text.
    pub(super) fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// Header `name`, or `""`.
    pub(super) fn header(&self, name: &str) -> String {
        self.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned()
    }
}

pub(super) fn client() -> reqwest::Client {
    reqwest::Client::new()
}

/// Sends `req` and reads the whole answer.
pub(super) async fn send(req: reqwest::RequestBuilder) -> Reply {
    let res = req.send().await.unwrap();
    let status = res.status().as_u16();
    let headers = res.headers().clone();
    let body = res.bytes().await.unwrap().to_vec();
    Reply { status, headers, body }
}

/// One request on port 8000 as `user`, a write from the dashboard's own
/// origin.
pub(super) async fn as_user(
    addr: SocketAddr,
    user: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Reply {
    let url = format!("http://{addr}{path}");
    let mut req = client()
        .request(method.parse().unwrap(), url)
        .header("X-Exedev-Userid", user)
        .header("X-Exedev-Email", "op@x.y")
        .header("Origin", DASH);
    if let Some(body) = body {
        req = req.header("Content-Type", "application/json").body(body.to_string());
    }
    send(req).await
}

/// One request on port 8000 as [`OPERATOR`].
pub(super) async fn operator(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Reply {
    as_user(addr, OPERATOR, method, path, body).await
}

/// One request on the agent port from `vm` (`X-Exedev-Source-Vm`).
pub(super) async fn agent(
    addr: SocketAddr,
    vm: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Reply {
    let url = format!("http://{addr}{path}");
    let mut req = client().request(method.parse().unwrap(), url).header(SOURCE_VM, vm);
    if let Some(body) = body {
        req = req.header("Content-Type", "application/json").body(body.to_string());
    }
    send(req).await
}

/// `POST /v1/chat/send` from `vm`.
pub(super) async fn post(addr: SocketAddr, vm: &str, body: Value) -> Reply {
    agent(addr, vm, "POST", "/v1/chat/send", Some(body)).await
}

/// An agent's send body: a place, a text and the step's key.
pub(super) fn body(conv: &str, text: &str, key: &str) -> Value {
    json!({"place": {"conv": conv}, "text": text, "key": key})
}

/// An agent's reply in the thread whose root is `root`.
pub(super) fn reply(conv: &str, root: i64, text: &str, key: &str) -> Value {
    json!({"place": {"conv": conv, "thread": root}, "text": text, "key": key})
}

/// `POST /v1/chat/blob` from `vm`: the bytes, their type and their name.
pub(super) async fn upload(
    addr: SocketAddr,
    vm: &str,
    name: &str,
    mime: &str,
    data: &[u8],
) -> Reply {
    let url = format!("http://{addr}/v1/chat/blob");
    let req = client()
        .post(url)
        .header(SOURCE_VM, vm)
        .header("Content-Type", mime)
        .header("X-Daffy-Filename", name)
        .body(data.to_vec());
    send(req).await
}

/// `vm`'s next batch, or `None` on 204.
pub(super) async fn poll(addr: SocketAddr, vm: &str, wait: u64) -> Option<Value> {
    let url = format!("http://{addr}/v1/inbound?wait={wait}");
    let res = client().get(url).header(SOURCE_VM, vm).send().await.unwrap();
    let status = res.status().as_u16();
    assert!(matches!(status, 200 | 204), "{status}");
    let body = res.bytes().await.unwrap();
    if status == 204 {
        return None;
    }
    Some(serde_json::from_slice(&body).unwrap())
}

/// `vm`'s items now, acked, each the event the queue holds.
pub(super) async fn drain(addr: SocketAddr, vm: &str) -> Vec<Value> {
    let Some(batch) = poll(addr, vm, 0).await else { return Vec::new() };
    let items = batch["items"].as_array().cloned().unwrap_or_default();
    let ids: Vec<i64> = items.iter().filter_map(|item| item["id"].as_i64()).collect();
    ack(addr, vm, &ids).await;
    items.into_iter().map(|item| item["event"].clone()).collect()
}

/// `vm` acks `ids`.
pub(super) async fn ack(addr: SocketAddr, vm: &str, ids: &[i64]) {
    let url = format!("http://{addr}/v1/inbound/ack");
    let req = client()
        .post(url)
        .header(SOURCE_VM, vm)
        .header("Content-Type", "application/json")
        .body(json!({"ids": ids}).to_string());
    assert_eq!(send(req).await.status, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agents_send_is_one_message_and_its_key_answers_the_same_id() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    let sent = post(addr, "pm", body("room:daffy", "hi", "pm/1/1")).await;
    // No such room: 404 with the rooms, and nothing stored.
    assert_eq!(sent.status, 404, "{}", sent.text());
    assert_eq!(sent.json()["code"], "unknown_room");
    assert!(sent.json()["error"].as_str().unwrap().contains("there is no room daffy."));
    let first = post(addr, "pm", body("dm/pm", "hello", "pm/1/2")).await;
    assert_eq!(first.status, 200, "{}", first.text());
    assert_eq!(first.json()["conv"], "dm/pm");
    let id = first.json()["id"].as_i64().unwrap();
    // The same key again: one message, and the first id.
    let again = post(addr, "pm", body("dm/pm", "hello", "pm/1/2")).await;
    assert_eq!((again.status, again.json()["id"].as_i64()), (200, Some(id)));
    // A key that committed answers true; one that did not, false.
    let committed =
        agent(addr, "pm", "POST", "/v1/chat/verify", Some(json!({"key": "pm/1/2"}))).await;
    assert_eq!(committed.json()["happened"], true);
    let never = agent(addr, "pm", "POST", "/v1/chat/verify", Some(json!({"key": "pm/1/3"}))).await;
    assert_eq!(never.json()["happened"], false);
    // pm's own message in its own DM wakes no agent.
    assert_eq!(drain(addr, "pm").await, Vec::<Value>::new());
    assert_eq!(drain(addr, "ci").await, Vec::<Value>::new());
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_posts_only_to_its_own_dm_and_its_rooms() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    // Another agent's DM is not its address.
    let foreign = post(addr, "pm", body("dm/ci", "psst", "pm/2/1")).await;
    assert_eq!(foreign.status, 403, "{}", foreign.text());
    assert_eq!(foreign.json()["code"], "address_not_allowed");
    // A room it is no member of either.
    let room =
        operator(addr, "POST", "/chat/api/rooms", Some(json!({"slug": "ops", "members": ["ci"]})))
            .await;
    assert_eq!(room.status, 200, "{}", room.text());
    let refused = post(addr, "pm", body("room/ops", "hi", "pm/2/2")).await;
    assert_eq!(refused.status, 403, "{}", refused.text());
    assert!(refused.json()["hint"].as_str().unwrap().contains("the rooms it may post to"));
    // A name that is no agent is 404 before any write.
    let unknown = post(addr, "nobody", body("dm/nobody", "hi", "nobody/1/1")).await;
    assert_eq!(unknown.status, 404, "{}", unknown.text());
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delivery_wakes_the_agents_long_poll() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    let waiting = tokio::spawn(async move { poll(addr, "pm", 30).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let asked = json!({"to": "pm", "text": "ping"});
    let sent = operator(addr, "POST", "/chat/send", Some(asked)).await;
    assert_eq!(sent.status, 200, "{}", sent.text());
    let batch = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .unwrap()
        .unwrap()
        .expect("the wake answered a batch");
    let items = batch["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1);
    let event = &items[0]["event"];
    assert_eq!(items[0]["family"], "web");
    assert_eq!(event["conversation"], "dm/pm");
    assert_eq!(event["sender"], format!("operator:{OPERATOR}"));
    assert_eq!(event["addressed"], "dm");
    assert_eq!(event["wake"], "now");
    assert_eq!(event["text"], "ping");
    fleetd.stop().await;
}
