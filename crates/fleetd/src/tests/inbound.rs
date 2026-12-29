//! The inbound queue (`fleetd/slack.md`, "Inbound queue") with no channel
//! mounted: its routes serve, a queued row wakes a waiting poll, and a
//! `fleet.db` with no Slack table still answers.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use daffy_core::fleet::SOURCE_VM;
use serde_json::{Value, json};

use super::{OPERATOR, add_agent, options};
use crate::{Feature, Fleet, Fleetd, features};

/// The queue and nothing that receives through it: no `slack`.
const FEATURES: &[Feature] = &[
    features::base::FEATURE,
    features::definitions::FEATURE,
    super::SUPERVISION_TABLES,
    features::inbound::FEATURE,
    super::PROBE,
];

async fn fleetd(dir: &std::path::Path) -> Fleetd {
    let mut o = options(dir, &Arc::default(), FEATURES);
    o.settings.operators = daffy_core::fleet::auth::Operators::full([OPERATOR]);
    crate::start(o).await.unwrap()
}

/// The probe's `POST /inbound/<agent>`: queues one row of family `probe`
/// and wakes the polls, as a feature that receives does after its
/// transaction commits. The queue has no producer of its own.
pub(super) async fn enqueue(State(fleet): State<Fleet>, Path(agent): Path<String>) -> Response {
    let (wake, event) = (fleet.clone(), json!({"text": "probe"}));
    let queued = crate::blocking(move || {
        let enqueued = fleet.write(|db| {
            db.transaction(|tx| {
                daffy_core::fleet::inbound::enqueue(tx.db(), &agent, "probe", &event, tx.now())
            })
        });
        enqueued.map_err(|e| crate::fleet::error_body(&e))
    })
    .await;
    match queued {
        Ok(id) => {
            features::inbound::wake(&wake);
            (StatusCode::OK, json!({"id": id}).to_string()).into_response()
        }
        Err(e) => crate::http::error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

/// `agent`'s long-poll (`wait` seconds): its batch, or `None` on 204.
async fn poll(addr: SocketAddr, agent: &str, wait: u64) -> Option<Value> {
    let url = format!("http://{addr}/v1/inbound?wait={wait}");
    let res = reqwest::Client::new().get(url).header(SOURCE_VM, agent).send().await.unwrap();
    let status = res.status().as_u16();
    assert!(matches!(status, 200 | 204), "{status}");
    if status == 204 {
        return None;
    }
    Some(serde_json::from_str(&res.text().await.unwrap()).unwrap())
}

/// `agent`'s long-poll's status and body, whatever it answers.
async fn answer(addr: SocketAddr, agent: &str) -> (u16, Value) {
    let url = format!("http://{addr}/v1/inbound?wait=0");
    let res = reqwest::Client::new().get(url).header(SOURCE_VM, agent).send().await.unwrap();
    let status = res.status().as_u16();
    (status, serde_json::from_str(&res.text().await.unwrap()).unwrap_or(Value::Null))
}

async fn ack(addr: SocketAddr, agent: &str, ids: &[i64]) -> (u16, Value) {
    let url = format!("http://{addr}/v1/inbound/ack");
    let res = reqwest::Client::new()
        .post(url)
        .header(SOURCE_VM, agent)
        .header("content-type", "application/json")
        .body(json!({"ids": ids}).to_string())
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    (status, serde_json::from_str(&res.text().await.unwrap()).unwrap())
}

/// `POST /inbound/<agent>` on the probe's public port: the row's id.
async fn queued(addr: SocketAddr, agent: &str) -> i64 {
    let url = format!("http://{addr}/inbound/{agent}");
    let res = reqwest::Client::new().post(url).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 200);
    let v: Value = serde_json::from_str(&res.text().await.unwrap()).unwrap();
    v["id"].as_i64().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_queue_serves_a_fleet_with_no_channel() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let (addr, public) = (fleetd.agent_addr(), fleetd.public_addr());
    add_agent(&fleetd, "pm").await;
    add_agent(&fleetd, "other").await;
    // Nothing queued: a poll that does not wait answers 204.
    assert_eq!(poll(addr, "pm", 0).await, None);
    // A row queued by a feature that is not a channel wakes a waiting poll.
    let waiting = tokio::spawn(async move { poll(addr, "pm", 30).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let id = queued(public, "pm").await;
    let batch = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .unwrap()
        .unwrap()
        .expect("the wake answered a batch");
    let items = batch["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"].as_i64(), Some(id));
    assert_eq!(items[0]["family"].as_str(), Some("probe"));
    // No Slack table on this `fleet.db`: no bot id, and no error.
    assert_eq!(batch["agents"], json!({}));
    // Another agent gets none of pm's rows.
    assert_eq!(poll(addr, "other", 0).await, None);
    // The ack deletes it; a second ack of it is no error.
    assert_eq!(ack(addr, "pm", &[id]).await, (200, json!({"acked": 1})));
    assert_eq!(ack(addr, "pm", &[id]).await, (200, json!({"acked": 0})));
    assert_eq!(poll(addr, "pm", 0).await, None);
    // An unknown agent is 404 on both routes.
    let (status, body) = answer(addr, "nobody").await;
    assert_eq!((status, body["code"].as_str()), (404, Some("not_found")));
    let (status, body) = ack(addr, "nobody", &[id]).await;
    assert_eq!((status, body["code"].as_str()), (404, Some("not_found")));
    fleetd.stop().await;
}
