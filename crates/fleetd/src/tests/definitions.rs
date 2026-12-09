use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use daffy_core::fleet::definitions::{DefinitionSaved, stamp};
use daffy_core::fleet::{AgentName, SOURCE_VM};
use daffy_core::{Hash, Seq};
use serde_json::{Value, json};

use super::options;
use super::socket::ask;
use crate::features::{self, definitions};

const PM: &str =
    "name = \"pm\"\nidentity = \"you plan\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";

async fn fleetd(dir: &Path) -> crate::Fleetd {
    crate::start(options(dir, &Arc::default(), features::FEATURES)).await.unwrap()
}

async fn op(fleetd: &crate::Fleetd, request: Value) -> Value {
    ask(fleetd.socket(), &[&request.to_string()]).await.remove(0)
}

/// `GET /v1/definition?after&wait` as VM `vm`: the status and the body.
async fn sync(addr: SocketAddr, vm: &str, after: u64, wait: u64) -> (u16, Value) {
    let url = format!("http://{addr}/v1/definition?after={after}&wait={wait}");
    let res = reqwest::Client::new().get(url).header(SOURCE_VM, vm).send().await.unwrap();
    let status = res.status().as_u16();
    let text = res.text().await.unwrap();
    (status, if text.is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap() })
}

#[tokio::test(flavor = "multi_thread")]
async fn an_added_agent_syncs_its_version_and_waits_for_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    let added = op(&fleetd, json!({"op": "def_add", "agent": "pm", "text": PM})).await;
    assert_eq!((added["version"].as_u64(), added["added"].as_bool()), (Some(1), Some(true)));
    let text = stamp(PM, 1);
    let label = format!("v1 (sha256:{})", &Hash::of(text.as_bytes()).hex()[..12]);
    assert_eq!(added["label"], label);
    let (status, body) = sync(addr, "pm", 0, 0).await;
    assert_eq!(status, 200);
    assert_eq!(body, json!({"version": 1, "sha256": Hash::of(text.as_bytes()), "text": text}));
    assert_eq!(sync(addr, "pm", 1, 0).await.0, 204);

    // A long-poll answers when the next version is saved.
    let poll = tokio::spawn(sync(addr, "pm", 1, 30));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = Instant::now();
    let next = format!("{PM}role = \"r\"\n");
    let pushed =
        op(&fleetd, json!({"op": "def_push", "agent": "pm", "text": next, "comment": "c"}));
    assert_eq!(pushed.await["version"], 2);
    let (status, body) = poll.await.unwrap();
    assert_eq!((status, body["version"].as_u64()), (200, Some(2)));
    assert!(body["text"].as_str().unwrap().contains("version = 2\n"));
    assert!(started.elapsed() < Duration::from_secs(10));
    let events = fleetd.fleet().reader().unwrap().events(Seq(0), 100).unwrap();
    let saved: Vec<u64> = events
        .iter()
        .filter_map(|e| e.payload::<DefinitionSaved>().unwrap())
        .map(|s| s.version)
        .collect();
    assert_eq!(saved, [1, 2]);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_vm_that_is_not_an_agent_gets_404_and_each_agent_only_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let addr = fleetd.agent_addr();
    let (status, body) = sync(addr, "pm", 0, 0).await;
    assert_eq!((status, body["code"].as_str()), (404, Some("not_found")), "{body}");
    assert!(body["hint"].as_str().unwrap().contains("daffy def add pm"), "{body}");
    op(&fleetd, json!({"op": "def_add", "agent": "pm", "text": PM})).await;
    let ops = PM.replace("\"pm\"", "\"ops\"");
    op(&fleetd, json!({"op": "def_add", "agent": "ops", "text": ops})).await;
    let (_, body) = sync(addr, "ops", 0, 0).await;
    assert!(body["text"].as_str().unwrap().starts_with("name = \"ops\""), "{body}");
    let fleet = fleetd.fleet();
    assert!(definitions::unknown(fleet, &AgentName::parse("pm").unwrap()).await.is_none());
    let refused = definitions::unknown(fleet, &AgentName::parse("qa").unwrap()).await.unwrap();
    assert_eq!(refused.status(), 404);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_socket_ops_save_show_log_diff_and_revert() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    op(&fleetd, json!({"op": "def_add", "agent": "pm", "text": PM})).await;
    let again = op(&fleetd, json!({"op": "def_add", "agent": "pm", "text": PM})).await;
    assert_eq!(again["code"], "conflict");
    let same = op(&fleetd, json!({"op": "def_push", "agent": "pm", "text": PM})).await;
    assert_eq!((same["version"].as_u64(), same["added"].as_bool()), (Some(1), Some(false)));
    let next = format!("{PM}role = \"r\"\n");
    op(&fleetd, json!({"op": "def_push", "agent": "pm", "text": next, "comment": "role"})).await;
    let typo = format!("{PM}[tools]\nenabeld = [\"read\"]\n");
    let bad = op(&fleetd, json!({"op": "def_push", "agent": "pm", "text": typo})).await;
    assert_eq!(bad["code"], "invalid");
    assert!(bad["error"].as_str().unwrap().contains("tools.enabeld"), "{bad}");
    // A JS plug-in that does not compile: refused, with its field and line.
    let js = format!("{PM}[context]\njs = '''\nconst a = 1;\nreturn {{;'''\n");
    let bad = op(&fleetd, json!({"op": "def_push", "agent": "pm", "text": js})).await;
    assert_eq!(bad["code"], "invalid");
    let error = bad["error"].as_str().unwrap();
    assert!(error.contains("context.js: the JS does not compile: SyntaxError"), "{bad}");
    assert!(error.contains("at line 2:"), "{bad}");

    let shown = op(&fleetd, json!({"op": "def_show", "agent": "pm", "version": 1})).await;
    assert_eq!(shown["text"], stamp(PM, 1));
    let latest = op(&fleetd, json!({"op": "def_show", "agent": "pm"})).await;
    assert_eq!(latest["version"], 2);
    let log = op(&fleetd, json!({"op": "def_log", "agent": "pm"})).await;
    assert_eq!(log["latest"], 2);
    assert_eq!(log["versions"][1]["comment"], "role");
    assert_eq!(log["versions"][0]["saved_by"], "operator");
    let diff = op(&fleetd, json!({"op": "def_diff", "agent": "pm", "a": 1, "b": 2})).await;
    assert_eq!(diff["fields"], json!(["role"]));
    assert!(diff["diff"].as_str().unwrap().contains("+ role = \"r\""), "{diff}");
    let back = op(&fleetd, json!({"op": "def_revert", "agent": "pm", "version": 1})).await;
    assert_eq!((back["version"].as_u64(), back["saved_by"].as_str()), (Some(3), Some("revert")));

    let missing = op(&fleetd, json!({"op": "def_show", "agent": "pm", "version": 9})).await;
    assert_eq!(missing["code"], "not_found");
    let nobody = op(&fleetd, json!({"op": "def_log", "agent": "qa"})).await;
    assert_eq!(nobody["code"], "not_found");
    let malformed = op(&fleetd, json!({"op": "def_push", "agent": "Not An Agent"})).await;
    assert_eq!(malformed["code"], "invalid");
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn versions_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let first = fleetd(dir.path()).await;
    op(&first, json!({"op": "def_add", "agent": "pm", "text": PM})).await;
    first.stop().await;
    let second = fleetd(dir.path()).await;
    let (status, body) = sync(second.agent_addr(), "pm", 0, 0).await;
    assert_eq!((status, body["version"].as_u64()), (200, Some(1)));
    second.stop().await;
}
