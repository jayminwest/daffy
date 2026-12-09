//! M7 through fleetd's real port and socket: a parent saves its subagent's
//! definition, each child syncs its own and pushes its own replica, and
//! `fleet_children` lists them.

use std::path::Path;
use std::sync::Arc;

use daffy_core::fleet::SOURCE_VM;
use daffy_core::log::payloads::{AgentResumed, PauseBy, SubagentStarted};
use daffy_core::log::{EventKind, NewEvent, Store};
use daffy_core::replica::{After, batch};
use daffy_core::{Clock, FakeClock};
use serde_json::{Value, json};

use super::options;
use super::socket::ask;
use crate::features;

const AGENT: &str = "x-daffy-agent";

fn parent(name: &str) -> String {
    format!(
        "name = \"{name}\"\nidentity = \"x\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
         tools.enabled = [\"read\", \"bash\"]\nlimits.daily_cost = \"10\"\n\
         children.models = [\"m\"]\n"
    )
}

fn lead(tools: &str) -> String {
    format!(
        "name = \"pm/lead\"\nidentity = \"You lead.\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
         operator.address = \"parent\"\nchannels.enabled = [\"parent\"]\n\
         tools.enabled = [{tools}]\nlimits.daily_cost = \"1\"\nchildren.models = [\"m\"]\n"
    )
}

/// A fleetd whose `agents` holds `pm` and `qa`.
async fn fleetd(dir: &Path) -> crate::Fleetd {
    let fleetd = crate::start(options(dir, &Arc::default(), features::FEATURES)).await.unwrap();
    let add =
        |name: &str| json!({"op": "def_add", "agent": name, "text": parent(name)}).to_string();
    let added = ask(fleetd.socket(), &[&add("pm"), &add("qa")]).await;
    assert!(added.iter().all(|a| a.get("code").is_none()), "{added:?}");
    fleetd
}

async fn answer(req: reqwest::RequestBuilder) -> (u16, Value) {
    let res = req.send().await.unwrap();
    let status = res.status().as_u16();
    let text = res.text().await.unwrap();
    (status, if text.is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap() })
}

/// `PUT /v1/children/<name>/definition` as VM `vm` with `x-daffy-agent: path`.
async fn put(fleetd: &crate::Fleetd, vm: &str, path: &str, name: &str, text: &str) -> (u16, Value) {
    let url = format!("http://{}/v1/children/{name}/definition", fleetd.agent_addr());
    let req = reqwest::Client::new().put(url).header(SOURCE_VM, vm).header(AGENT, path);
    let body = json!({ "text": text }).to_string();
    answer(req.header("content-type", "application/json").body(body)).await
}

async fn sync(fleetd: &crate::Fleetd, vm: &str, path: &str) -> (u16, Value) {
    let url = format!("http://{}/v1/definition?after=0&wait=0", fleetd.agent_addr());
    answer(reqwest::Client::new().get(url).header(SOURCE_VM, vm).header(AGENT, path)).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_parent_saves_its_subagents_definition_and_the_subagent_syncs_it() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let (status, body) = put(&fleetd, "pm", "pm", "lead", &lead("\"read\"")).await;
    assert_eq!((status, body["version"].as_u64()), (200, Some(1)), "{body}");
    let again = put(&fleetd, "pm", "pm", "lead", &lead("\"read\"")).await;
    assert_eq!(again.1["version"], 1, "the same text adds no version");

    let (status, body) = sync(&fleetd, "pm", "pm/lead").await;
    assert_eq!((status, body["version"].as_u64()), (200, Some(1)), "{body}");
    assert!(body["text"].as_str().unwrap().contains("name = \"pm/lead\""), "{body}");
    assert_eq!(body["sha256"], again.1["sha256"]);
    let (status, body) = sync(&fleetd, "pm", "pm").await;
    assert!(body["text"].as_str().unwrap().contains("name = \"pm\""), "{status} {body}");
    let (status, body) = sync(&fleetd, "pm", "pm/sub-3").await;
    assert_eq!((status, body["code"].as_str()), (404, Some("not_found")), "{body}");
    let (status, body) = sync(&fleetd, "qa", "pm/lead").await;
    assert_eq!((status, body["code"].as_str()), (403, Some("wrong_agent")), "{body}");
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_beyond_the_parent_is_422_with_each_field_and_only_the_agent_saves() {
    let dir = tempfile::tempdir().unwrap();
    let fleetd = fleetd(dir.path()).await;
    let (status, body) = put(&fleetd, "pm", "pm", "lead", &lead("\"read\", \"send\"")).await;
    assert_eq!((status, body["code"].as_str()), (422, Some("invalid")), "{body}");
    let errors = body["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{body}");
    assert_eq!(errors[0]["field"], "tools.enabled", "{body}");
    let (status, body) = put(&fleetd, "pm", "pm", "sub-1", &lead("\"read\"")).await;
    assert_eq!((status, body["errors"][0]["field"].as_str()), (422, Some("name")), "{body}");
    for (vm, path) in [("pm", "pm/lead"), ("pm", "pm/sub-1"), ("qa", "pm")] {
        let (status, body) = put(&fleetd, vm, path, "lead", &lead("\"read\"")).await;
        assert_eq!((status, body["code"].as_str()), (403, Some("wrong_agent")), "{vm} {path}");
    }
    let (status, body) = sync(&fleetd, "pm", "pm/lead").await;
    assert_eq!((status, body["code"].as_str()), (404, Some("not_found")), "nothing saved: {body}");
    fleetd.stop().await;
}

fn log(dir: &Path, path: &str, parent: Option<&str>, clock: &Arc<FakeClock>) -> Store {
    let file = dir.join(format!("{}.agent.db", path.replace('/', "-")));
    let c: Arc<dyn Clock> = clock.clone();
    let mut store = match parent {
        Some(p) => Store::create_child(&file, path, p, c).unwrap(),
        None => Store::create(&file, path, c).unwrap(),
    };
    let e = EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator });
    store.append(NewEvent::new(e)).unwrap();
    store
}

async fn push(fleetd: &crate::Fleetd, path: &str, store: &Store) -> (u16, Value) {
    let url = format!("http://{}/v1/replica", fleetd.agent_addr());
    let push = batch(store, &After::start(), 1 << 20).unwrap();
    let req = reqwest::Client::new().post(url).header(SOURCE_VM, "pm").header(AGENT, path);
    let body = serde_json::to_vec(&push).unwrap();
    answer(req.header("content-type", "application/json").body(body)).await
}

#[tokio::test(flavor = "multi_thread")]
async fn each_child_pushes_its_own_replica_and_fleet_children_lists_it() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path()).await;
    let mut pm = log(dir.path(), "pm", None, &clock);
    let started = SubagentStarted { name: "lead".into(), definition: "1".into() };
    pm.append(NewEvent::new(EventKind::SubagentStarted(started))).unwrap();
    assert_eq!(push(&fleetd, "pm", &pm).await.0, 200);
    for path in ["pm/lead", "pm/lead/sub-2"] {
        let parent = path.rsplit_once('/').unwrap().0;
        let (status, body) =
            push(&fleetd, path, &log(dir.path(), path, Some(parent), &clock)).await;
        assert_eq!(status, 200, "{path}: {body}");
    }
    let replicas = dir.path().join("replicas");
    assert!(replicas.join("pm/lead/sub-2.db").exists());
    for d in ["pm", "pm/lead"] {
        let mode = std::fs::metadata(replicas.join(d)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{d}");
    }
    let url = format!("http://{}/v1/replica/state", fleetd.agent_addr());
    let req = reqwest::Client::new().get(url).header(SOURCE_VM, "pm").header(AGENT, "pm/lead");
    let (status, body) = answer(req).await;
    assert_eq!((status, body["replicated_seq"].as_u64()), (200, Some(1)), "{body}");
    // A child's push names its parent: pm's log is not pm/sub-9's.
    let (status, body) = push(&fleetd, "pm/sub-9", &pm).await;
    assert_eq!((status, body["error"].as_str()), (409, Some("wrong_agent")), "{body}");

    let ops = [
        json!({"op": "fleet_children", "agent": "pm"}).to_string(),
        json!({"op": "fleet_children", "agent": "qa"}).to_string(),
        json!({"op": "fleet_children", "agent": "ops"}).to_string(),
    ];
    let got = ask(fleetd.socket(), &ops.iter().map(String::as_str).collect::<Vec<_>>()).await;
    let paths: Vec<&str> = got[0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["pm/lead"], "{}", got[0]);
    assert_eq!(
        (got[0]["children"][0]["kind"].as_str(), got[0]["children"][0]["status"].as_str()),
        (Some("subagent"), Some("idle"))
    );
    assert_eq!(got[1], json!({"agent": "qa", "children": []}));
    assert_eq!(got[2]["code"], "not_found", "{}", got[2]);
    child_status(&fleetd).await;
    fleetd.stop().await;
}

/// `fleet_status` of a child path: its row and its own 24 h usage, with
/// its descendants' but not its parent's.
async fn child_status(fleetd: &crate::Fleetd) {
    let now = fleetd.fleet().clock().now().as_millis();
    for (path, read) in [("pm", 5000), ("pm/lead", 300), ("pm/lead/sub-2", 40), ("qa", 7)] {
        let insert = |db: &mut daffy_core::fleet::FleetDb| {
            db.db().execute(
                "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash,
                 bytes, input_tokens, output_tokens, cache_read, cache_write, cost_micros)
                 VALUES (?1, 1, ?2, 'm', 'h', 1, 100, 10, ?3, 0, 1000)",
                rusqlite::params![path, now, read],
            )?;
            Ok(())
        };
        fleetd.fleet().write(insert).unwrap();
    }
    let ops = ["pm/lead", "pm/sub-9", "ops/lead", "pm/lead/x/y"]
        .map(|a| json!({"op": "fleet_status", "agent": a}).to_string());
    let got = ask(fleetd.socket(), &ops.iter().map(String::as_str).collect::<Vec<_>>()).await;
    let lead = &got[0];
    assert_eq!((lead["path"].as_str(), lead["kind"].as_str()), (Some("pm/lead"), Some("subagent")));
    assert_eq!(lead["status"], "idle", "{lead}");
    assert_eq!(lead["usage"]["calls"], 2, "{lead}");
    assert_eq!(lead["usage"]["cache_read"], 340, "{lead}");
    assert_eq!(lead["cost_micros"], 2000, "{lead}");
    assert_eq!(got[1]["code"], "not_found", "{}", got[1]);
    assert!(got[1]["hint"].as_str().unwrap().contains("daffy fleet children pm"), "{}", got[1]);
    assert_eq!(got[2]["code"], "not_found", "{}", got[2]);
    assert_eq!(got[3]["code"], "invalid", "{}", got[3]);
}

/// `GET /v1/control?wait=0` of VM pm with `x-daffy-agent: path`.
async fn control(fleetd: &crate::Fleetd, path: &str) -> (u16, Value) {
    let url = format!("http://{}/v1/control?after=0&wait=0", fleetd.agent_addr());
    answer(reqwest::Client::new().get(url).header(SOURCE_VM, "pm").header(AGENT, path)).await
}

/// `fleet_command` of `command` to `agent`, as `daffy fleet <command>`.
async fn command(fleetd: &crate::Fleetd, agent: &str, command: &str) -> Value {
    let line =
        json!({"op": "fleet_command", "agent": agent, "command": command, "reason": "check"});
    ask(fleetd.socket(), &[&line.to_string()]).await.remove(0)
}

// fleetd/supervision.md, "Tests": the operator's command to a subagent
// (daffy-acac).
#[tokio::test(flavor = "multi_thread")]
async fn an_operators_command_to_a_subagent_reaches_only_its_poll() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path()).await;
    let mut pm = log(dir.path(), "pm", None, &clock);
    let started = SubagentStarted { name: "lead".into(), definition: "1".into() };
    pm.append(NewEvent::new(EventKind::SubagentStarted(started))).unwrap();
    assert_eq!(push(&fleetd, "pm", &pm).await.0, 200);

    let queued = command(&fleetd, "pm/lead", "pause").await;
    assert_eq!((queued["agent"].as_str(), queued["op"].as_str()), (Some("pm/lead"), Some("pause")));
    let (status, cmds) = control(&fleetd, "pm/lead").await;
    assert_eq!(status, 200, "{cmds}");
    let got = (cmds[0]["agent"].as_str(), cmds[0]["by"].as_str(), cmds[0]["reason"].as_str());
    assert_eq!(got, (Some("pm/lead"), Some("operator"), Some("operator: check")));
    assert_eq!(control(&fleetd, "pm").await.0, 204, "not the parent's");

    let url = format!("http://{}/v1/control/ack", fleetd.agent_addr());
    let body = json!({"id": cmds[0]["id"], "seq": 2}).to_string();
    let ack = |path: &str| {
        let req = reqwest::Client::new().post(&url).header(SOURCE_VM, "pm").header(AGENT, path);
        req.header("content-type", "application/json").body(body.clone())
    };
    assert_eq!(answer(ack("pm")).await.0, 404, "the parent cannot ack it");
    assert_eq!(answer(ack("pm/lead")).await.0, 200);
    assert_eq!(control(&fleetd, "pm/lead").await.0, 204, "acked");
    let (status, body) = control(&fleetd, "pm/sub-3").await;
    assert_eq!((status, body["code"].as_str()), (404, Some("not_found")), "{body}");
    assert_eq!(control(&fleetd, "qa/lead").await.0, 403);

    for (path, code) in [("pm/old", "not_found"), ("pm/sub-3", "invalid"), ("ops/x", "not_found")] {
        assert_eq!(command(&fleetd, path, "pause").await["code"], code, "{path}");
    }
    assert_eq!(command(&fleetd, "pm/lead", "stop").await["code"], "invalid");
    fleetd.stop().await;
}
