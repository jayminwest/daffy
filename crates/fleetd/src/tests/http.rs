use std::net::SocketAddr;
use std::sync::Arc;

use daffy_core::FakeClock;
use daffy_core::fleet::SOURCE_VM;
use serde_json::Value;

use super::{options, probe};
use crate::Feature;

/// The procedures' tables and the public `POST /proc/<name>` trigger URL.
const PROC_FEATURES: &[Feature] = &[
    crate::features::base::FEATURE,
    crate::features::procedures::FEATURE,
    crate::features::proc_triggers::FEATURE,
];

async fn get(addr: SocketAddr, path: &str, vm: &[&str]) -> (u16, String) {
    let mut req = reqwest::Client::new().get(format!("http://{addr}{path}"));
    for v in vm {
        req = req.header(SOURCE_VM, *v);
    }
    let res = req.send().await.unwrap();
    (res.status().as_u16(), res.text().await.unwrap())
}

fn code(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap();
    v["code"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn no_v1_path_answers_a_request_without_source_vm() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    for path in ["/v1/whoami", "/v1/definition", "/v1/no/such/path", "/v1/"] {
        let (status, body) = get(addr, path, &[]).await;
        assert_eq!(status, 401, "{path}: {body}");
        assert_eq!(code(&body), "no_caller", "{path}");
        assert!(body.contains("peer integration"), "{body}");
        let (status, _) = get(addr, path, &[""]).await;
        assert_eq!(status, 401, "{path} with an empty header");
        let (status, _) = get(addr, path, &["a", "b"]).await;
        assert_eq!(status, 401, "{path} with two headers");
    }
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_v1_handler_sees_the_source_vm_as_its_caller() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.agent_addr();
    assert_eq!(get(addr, "/v1/whoami", &["pm"]).await, (200, "pm".into()));
    assert_eq!(get(addr, "/v1/whoami", &["build-bot-2"]).await, (200, "build-bot-2".into()));
    let (status, body) = get(addr, "/v1/whoami", &["Not.An-Agent"]).await;
    assert_eq!((status, code(&body).as_str()), (404, "not_found"), "{body}");
    let (status, body) = get(addr, "/v1/no/such/path", &["pm"]).await;
    assert_eq!((status, code(&body).as_str()), (404, "not_found"), "{body}");
    // Outside /v1 is the dashboard, which no agent gets (tests/auth.rs).
    let (status, body) = get(addr, "/whoami", &["pm"]).await;
    assert_eq!((status, code(&body).as_str()), (403, "agent_not_allowed"), "{body}");
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_public_port_serves_only_public_routes() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = probe(dir.path()).await;
    let addr = fleetd.public_addr();
    assert_eq!(get(addr, "/public/events", &[]).await, (200, "public".into()));
    for path in ["/v1/whoami", "/whoami", "/"] {
        let (status, body) = get(addr, path, &["pm"]).await;
        assert_eq!(status, 404, "{path}: {body}");
        assert!(!body.contains("pm"), "{body}");
    }
    // The Slack routes are gone: no install redirect and no event request.
    for path in ["/slack/oauth", "/slack/events/pm"] {
        let (status, body) = get(addr, path, &[]).await;
        assert_eq!(status, 404, "GET {path}: {body}");
        let res = reqwest::Client::new()
            .post(format!("http://{addr}{path}"))
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status().as_u16(), 404, "POST {path}");
    }
    // And the private port does not serve the public routes, also not to
    // an operator.
    let op = reqwest::Client::new()
        .get(format!("http://{}/public/events", fleetd.agent_addr()))
        .header("X-Exedev-Userid", super::OPERATOR)
        .send()
        .await
        .unwrap();
    assert_eq!(op.status().as_u16(), 404);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_public_port_keeps_the_proc_trigger_url_mounted() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = crate::start(options(dir.path(), &clock, PROC_FEATURES)).await.unwrap();
    let addr = fleetd.public_addr();
    // POST /proc/<name> is mounted: with no token it is 401, not 404.
    let res = reqwest::Client::new()
        .post(format!("http://{addr}/proc/pm"))
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 401);
    // And no Slack path is mounted beside it.
    for path in ["/slack/oauth", "/slack/events/pm"] {
        let (status, body) = get(addr, path, &[]).await;
        assert_eq!(status, 404, "{path}: {body}");
    }
    fleetd.stop().await;
}
