//! The watch over child replicas (`agentd/replication.md`, "Lag" and
//! "Failures", M7): a child's replica raises `replication_lag` and
//! `replica_corrupt`, and a child that ended raises no lag.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use daffy_core::children::ChildContext;
use daffy_core::fleet::{Alert, SOURCE_VM};
use daffy_core::log::payloads::{
    AgentResumed, InboxItem, ModelId, PauseBy, SubagentEnded, SubagentStarted, SubsessionStarted,
};
use daffy_core::log::{EventKind, NewEvent, Source, Store};
use daffy_core::replica::{After, batch};
use daffy_core::{FakeClock, Seq, Timestamp};
use serde_json::Value;

use crate::tests::options;
use crate::tests::socket::ask;
use crate::{Fleetd, features};

/// A fleetd whose `agents` holds `pm`.
async fn fleetd(dir: &Path, clock: &Arc<FakeClock>) -> Fleetd {
    let fleetd = crate::start(options(dir, clock, features::FEATURES)).await.unwrap();
    let text = "name = \"pm\"\nidentity = \"x\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";
    let add = serde_json::json!({"op": "def_add", "agent": "pm", "text": text}).to_string();
    let added = ask(fleetd.socket(), &[&add]).await;
    assert!(added[0].get("code").is_none(), "{added:?}");
    fleetd
}

/// The log of `name`, a child of `parent`, with `events` appended.
fn log(
    dir: &Path,
    name: &str,
    parent: Option<&str>,
    clock: &Arc<FakeClock>,
    events: &[EventKind],
) -> Store {
    let file = dir.join(format!("{}.agent.db", name.replace('/', "-")));
    let mut store = match parent {
        Some(p) => Store::create_child(&file, name, p, clock.clone()).unwrap(),
        None => Store::create(&file, name, clock.clone()).unwrap(),
    };
    for e in events {
        store.append(NewEvent::new(e.clone())).unwrap();
    }
    store
}

fn resumed() -> EventKind {
    EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator })
}

fn started(step_id: u64) -> EventKind {
    EventKind::SubsessionStarted(SubsessionStarted {
        step_id: Seq(step_id),
        context: ChildContext::Fresh,
        model: ModelId("cheap".into()),
        tools: Vec::new(),
        worktree: None,
        unit: format!("daffy-sub-{step_id}"),
    })
}

/// The `subsession:<step_id>` item of a subsession that ended `done`.
fn ended(step_id: u64) -> EventKind {
    EventKind::InboxReceived(InboxItem {
        source: Source::new(format!("subsession:{step_id}")),
        sender: None,
        sent_at: Timestamp(1_000),
        dedupe_key: format!("subsession:{step_id}"),
        body: "result".into(),
        meta: serde_json::json!({"step_id": step_id, "status": "done", "ended_at": 1_000}),
        ambient: false,
    })
}

/// Pushes the whole log of `store` from VM `vm`, which names its path.
async fn push(addr: SocketAddr, vm: &str, store: &Store) -> (u16, Value) {
    let name = store.agent().unwrap().name;
    let body = batch(store, &After::start(), 1 << 20).unwrap();
    let res = reqwest::Client::new()
        .post(format!("http://{addr}/v1/replica"))
        .header(SOURCE_VM, vm)
        .header("x-daffy-agent", name)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&body).unwrap())
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    (status, serde_json::from_slice(&res.bytes().await.unwrap()).unwrap())
}

/// The `code` alerts fleetd raised about `agent`.
fn raised(fleetd: &Fleetd, agent: &str, code: &str) -> Vec<Alert> {
    let events = fleetd.fleet().write(|db| db.events(Seq(0), 1000)).unwrap();
    events
        .into_iter()
        .filter(|e| e.agent.as_deref() == Some(agent))
        .filter_map(|e| e.payload::<Alert>().unwrap())
        .filter(|a| a.code == code)
        .collect()
}

/// Waits for the watch to raise `code` about `agent`, and gives them.
async fn wait(fleetd: &Fleetd, agent: &str, code: &str) -> Vec<Alert> {
    for _ in 0..50 {
        let found = raised(fleetd, agent, code);
        if !found.is_empty() {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    raised(fleetd, agent, code)
}

/// The replica paths the watch reads: every depth of `replicas/`, the
/// agent's and each child's, and no path deeper than A3 allows.
#[test]
fn the_watch_lists_replica_files_at_every_depth() {
    let dir = tempfile::tempdir().unwrap();
    let replicas = dir.path().join("replicas");
    for file in ["pm.db", "pm/lead.db", "pm/lead/sub-3.db", "run-1/c1-1.db"] {
        let path = replicas.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"").unwrap();
    }
    std::fs::create_dir_all(replicas.join("pm/lead/sub-3")).unwrap();
    std::fs::write(replicas.join("pm/lead/sub-3/deep.db"), b"").unwrap();
    let mut out = Vec::new();
    super::walk(&replicas, "", 0, &mut out);
    out.sort();
    assert_eq!(out, ["pm", "pm/lead", "pm/lead/sub-3", "run-1/c1-1"]);
}

/// agentd/replication.md, "Lag": a child's replica that goes silent is
/// fleetd's `replication_lag` for the child's path, once.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_child_replica_raises_replication_lag_once() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path(), &clock).await;
    let addr = fleetd.agent_addr();
    let pm = log(dir.path(), "pm", None, &clock, &[resumed()]);
    assert_eq!(push(addr, "pm", &pm).await.0, 200);
    let child = log(dir.path(), "pm/sub-3", Some("pm"), &clock, &[resumed(), resumed()]);
    assert_eq!(push(addr, "pm", &child).await.0, 200);

    clock.advance(Duration::from_mins(3));
    let found = wait(&fleetd, "pm/sub-3", "replication_lag").await;
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].text.contains("no contact with fleetd for 3m"), "{}", found[0].text);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(raised(&fleetd, "pm/sub-3", "replication_lag").len(), 1);
    fleetd.stop().await;
}

/// core/children.md, "End": an ended subsession and an ended subagent push
/// no more events, so their silent replicas raise no `replication_lag`
/// while a child that has not ended does.
#[tokio::test(flavor = "multi_thread")]
async fn an_ended_child_raises_no_replication_lag() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path(), &clock).await;
    let addr = fleetd.agent_addr();
    let events = [
        started(3),
        EventKind::SubagentStarted(SubagentStarted { name: "lead".into(), definition: "1".into() }),
        ended(3),
        EventKind::SubagentEnded(SubagentEnded { name: "lead".into(), reason: "done".into() }),
        started(4),
    ];
    let pm = log(dir.path(), "pm", None, &clock, &events);
    assert_eq!(push(addr, "pm", &pm).await.0, 200);
    for child in ["pm/sub-3", "pm/lead", "pm/sub-4"] {
        let store = log(dir.path(), child, Some("pm"), &clock, &[resumed()]);
        assert_eq!(push(addr, "pm", &store).await.0, 200, "{child}");
    }

    // `pm/sub-4` has no item in `pm`'s log: it has not ended, and it lags.
    clock.advance(Duration::from_mins(3));
    assert_eq!(wait(&fleetd, "pm/sub-4", "replication_lag").await.len(), 1);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(raised(&fleetd, "pm/sub-3", "replication_lag").len(), 0);
    assert_eq!(raised(&fleetd, "pm/lead", "replication_lag").len(), 0);
    fleetd.stop().await;
}

/// agentd/replication.md, "Failures": a child's replica that is not SQLite
/// raises one `replica_corrupt` for the child's path, its push gets 500
/// `db_corrupt`, and `daffy replica rebuild <path>` repairs it.
#[tokio::test(flavor = "multi_thread")]
async fn a_corrupt_child_replica_raises_replica_corrupt_once() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path(), &clock).await;
    let addr = fleetd.agent_addr();
    let file = daffy_core::replica::file(fleetd.fleet().data(), "pm/sub-3");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, vec![0x5a; 8192]).unwrap();

    let found = wait(&fleetd, "pm/sub-3", "replica_corrupt").await;
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].text.contains("daffy replica rebuild pm/sub-3"), "{}", found[0].text);
    let child = log(dir.path(), "pm/sub-3", Some("pm"), &clock, &[resumed()]);
    let (status, body) = push(addr, "pm", &child).await;
    assert_eq!((status, body["code"].as_str()), (500, Some("db_corrupt")), "{body}");

    let rebuilt = ask(fleetd.socket(), &[r#"{"op":"replica_rebuild","agent":"pm/sub-3"}"#]).await;
    assert!(rebuilt[0].get("code").is_none(), "{rebuilt:?}");
    assert_eq!(push(addr, "pm", &child).await.0, 200);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(raised(&fleetd, "pm/sub-3", "replica_corrupt").len(), 1);
    fleetd.stop().await;
}
