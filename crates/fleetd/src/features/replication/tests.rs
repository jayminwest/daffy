//! The replication feature through fleetd's real port and socket, with
//! pushes built by the core from a real agent `Store`.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use daffy_core::fleet::{Alert, SOURCE_VM};
use daffy_core::log::payloads::{AgentResumed, DefinitionLoaded, PauseBy};
use daffy_core::log::{EventKind, NewEvent, Store};
use daffy_core::replica::{Accepted, After, Push, Refusal, Reject, State, batch};
use daffy_core::{FakeClock, Seq};
use serde_json::Value;

use crate::tests::options;
use crate::tests::socket::ask;
use crate::{Fleetd, features};

/// A fleetd whose `agents` holds `pm` and `b`.
async fn fleetd(dir: &Path, clock: &Arc<FakeClock>) -> Fleetd {
    let fleetd = crate::start(options(dir, clock, features::FEATURES)).await.unwrap();
    let add = |name: &str| {
        let text = format!(
            "name = \"{name}\"\nidentity = \"x\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n"
        );
        serde_json::json!({"op": "def_add", "agent": name, "text": text}).to_string()
    };
    let added = ask(fleetd.socket(), &[&add("pm"), &add("b")]).await;
    assert!(added.iter().all(|a| a.get("code").is_none()), "{added:?}");
    fleetd
}

fn agent(dir: &Path, name: &str, clock: &Arc<FakeClock>, events: usize) -> Store {
    let mut store =
        Store::create(&dir.join(format!("{name}.agent.db")), name, clock.clone()).unwrap();
    for _ in 0..events {
        let e = EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator });
        store.append(NewEvent::new(e)).unwrap();
    }
    store
}

async fn post(addr: SocketAddr, vm: &str, push: &Push) -> (u16, Value) {
    let res = reqwest::Client::new()
        .post(format!("http://{addr}/v1/replica"))
        .header(SOURCE_VM, vm)
        .body(serde_json::to_vec(push).unwrap())
        .header("content-type", "application/json")
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    (status, serde_json::from_slice(&res.bytes().await.unwrap()).unwrap())
}

async fn get(addr: SocketAddr, vm: &str, path: &str) -> (u16, Vec<u8>) {
    let res = reqwest::Client::new()
        .get(format!("http://{addr}/v1/replica{path}"))
        .header(SOURCE_VM, vm)
        .send()
        .await
        .unwrap();
    (res.status().as_u16(), res.bytes().await.unwrap().to_vec())
}

async fn state(addr: SocketAddr, vm: &str) -> State {
    let (status, body) = get(addr, vm, "/state").await;
    assert_eq!(status, 200);
    serde_json::from_slice(&body).unwrap()
}

fn refusal(body: Value) -> Reject {
    serde_json::from_value::<Refusal>(body).unwrap().error
}

/// A request from VM `pm` whose `x-daffy-agent` is `path`.
fn named(req: reqwest::RequestBuilder, path: &str) -> reqwest::RequestBuilder {
    req.header(SOURCE_VM, "pm").header("x-daffy-agent", path)
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_vms_agent_may_push_or_read_its_replica() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path(), &clock).await;
    let addr = fleetd.agent_addr();
    let pm = agent(dir.path(), "pm", &clock, 2);
    let push = serde_json::to_vec(&batch(&pm, &After::start(), 1 << 20).unwrap()).unwrap();
    let client = reqwest::Client::new();
    let url = format!("http://{addr}/v1/replica");
    for path in ["b", "b/sub-3", "pm/a/b"] {
        let post = named(client.post(&url), path).header("content-type", "application/json");
        let res = post.body(push.clone()).send().await.unwrap();
        assert_eq!(res.status(), 409, "{path}");
        let body: Value = serde_json::from_slice(&res.bytes().await.unwrap()).unwrap();
        let hint = body["hint"].as_str().unwrap().to_owned();
        assert_eq!(refusal(body), Reject::WrongAgent, "{path}");
        assert!(hint.contains("x-daffy-agent is"), "{hint}");
        for route in ["state", "restore"] {
            let res = named(client.get(format!("{url}/{route}")), path).send().await.unwrap();
            assert_eq!(res.status(), 409, "{route} {path}");
            let body: Value = serde_json::from_slice(&res.bytes().await.unwrap()).unwrap();
            assert_eq!(refusal(body), Reject::WrongAgent, "{route} {path}");
        }
    }
    assert!(!dir.path().join("replicas/pm.db").exists(), "a refusal makes no replica");
    let post = named(client.post(&url), "pm").header("content-type", "application/json");
    assert_eq!(post.body(push).send().await.unwrap().status(), 200);
    let res = named(client.get(format!("{url}/state")), "pm").send().await.unwrap();
    assert_eq!(res.status(), 200);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_pushes_its_log_and_reads_its_state() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path(), &clock).await;
    let addr = fleetd.agent_addr();
    let pm = agent(dir.path(), "pm", &clock, 5);
    let none = state(addr, "pm").await;
    assert_eq!((none.epoch, none.replicated_seq), (None, Seq(0)));

    let (status, body) = post(addr, "pm", &batch(&pm, &After::start(), 1 << 20).unwrap()).await;
    assert_eq!(status, 200, "{body}");
    let ok: Accepted = serde_json::from_value(body).unwrap();
    assert_eq!(ok.replicated_seq, Seq(5));
    let now = state(addr, "pm").await;
    assert_eq!(
        (now.epoch, now.replicated_seq, now.last_hash),
        (Some(1), Seq(5), ok.last_hash.clone())
    );
    let file = dir.path().join("replicas/pm.db");
    let mode =
        std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&file).unwrap().permissions());
    assert_eq!(mode & 0o777, 0o600);
    let replica = Store::open(&file, clock.clone()).unwrap();
    assert_eq!(replica.rows(Seq(0), u64::MAX).unwrap(), pm.rows(Seq(0), u64::MAX).unwrap());

    // `daffy def log` shows the version of the last `definition_loaded`.
    let log = r#"{"op":"def_log","agent":"pm"}"#;
    assert_eq!(ask(fleetd.socket(), &[log]).await[0]["running"], Value::Null);
    let text = "name = \"pm\"\nversion = 1\n".to_owned();
    let loaded = DefinitionLoaded { version: "v1".into(), text };
    let mut pm = pm;
    pm.append(NewEvent::new(EventKind::DefinitionLoaded(loaded))).unwrap();
    let after = After { seq: ok.replicated_seq, hash: ok.last_hash };
    assert_eq!(post(addr, "pm", &batch(&pm, &after, 1 << 20).unwrap()).await.0, 200);
    assert_eq!(ask(fleetd.socket(), &[log]).await[0]["running"], 1);

    // A copy of pm's log on VM `b`.
    let (status, body) = post(addr, "b", &batch(&pm, &After::start(), 1 << 20).unwrap()).await;
    assert_eq!((status, refusal(body)), (409, Reject::WrongAgent));
    // `b` is a known agent, and the refusal leaves it no replica.
    assert!(!dir.path().join("replicas/b.db").exists());
    assert_eq!(state(addr, "b").await.epoch, None);
    // `b`'s own log still makes its replica.
    let b = agent(dir.path(), "b", &clock, 2);
    let (status, body) = post(addr, "b", &batch(&b, &After::start(), 1 << 20).unwrap()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(state(addr, "b").await.replicated_seq, Seq(2));
    // A VM that is not in `agents`.
    let (status, body) = post(addr, "nobody", &batch(&pm, &After::start(), 1 << 20).unwrap()).await;
    assert_eq!((status, body["code"].as_str()), (404, Some("not_found")));
    assert_eq!(get(addr, "nobody", "/state").await.0, 404);
    // Seqs with a gap.
    let mut gap = batch(&pm, &After::start(), 1 << 20).unwrap();
    gap.events.remove(1);
    let (status, body) = post(addr, "pm", &gap).await;
    assert_eq!((status, body["code"].as_str()), (400, Some("invalid")));
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_bumps_the_epoch_and_serves_the_file_once() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path(), &clock).await;
    let addr = fleetd.agent_addr();
    let mut pm = agent(dir.path(), "pm", &clock, 3);
    post(addr, "pm", &batch(&pm, &After::start(), 1 << 20).unwrap()).await;
    assert_eq!(get(addr, "pm", "/restore").await.0, 409);

    let answers = ask(
        fleetd.socket(),
        &[r#"{"op":"restore","agent":"pm"}"#, r#"{"op":"restore","agent":"nobody"}"#],
    )
    .await;
    assert_eq!(answers[0]["epoch"], 2);
    assert_eq!(answers[0]["replicated_seq"], 3);
    assert_eq!(answers[1]["code"], "not_found");
    let event = fleetd.fleet().write(|db| db.last_event()).unwrap().unwrap();
    assert_eq!((event.kind.as_str(), event.agent.as_deref()), ("restore_started", Some("pm")));

    // The old disk sends with epoch 1.
    pm.append(NewEvent::new(EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator })))
        .unwrap();
    let now = state(addr, "pm").await;
    let after = After { seq: now.replicated_seq, hash: now.last_hash };
    let (status, body) = post(addr, "pm", &batch(&pm, &after, 1 << 20).unwrap()).await;
    assert_eq!((status, refusal(body)), (409, Reject::StaleEpoch));
    assert_eq!(state(addr, "pm").await.replicated_seq, Seq(3));

    let (status, bytes) = get(addr, "pm", "/restore").await;
    assert_eq!(status, 200);
    let file = dir.path().join("restored.db");
    std::fs::write(&file, bytes).unwrap();
    let restored = Store::open(&file, clock.clone()).unwrap();
    restored.check_integrity().unwrap();
    assert_eq!(restored.agent().unwrap().epoch, 2);
    assert_eq!(restored.last_seq().unwrap(), Seq(3));
    // The restored agent's first push closes the download.
    let (status, _) = post(addr, "pm", &batch(&restored, &after, 1 << 20).unwrap()).await;
    assert_eq!(status, 200);
    assert_eq!(get(addr, "pm", "/restore").await.0, 409);
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_empties_the_replica_and_the_agent_is_told_it_is_behind() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path(), &clock).await;
    let addr = fleetd.agent_addr();
    let pm = agent(dir.path(), "pm", &clock, 4);
    post(addr, "pm", &batch(&pm, &After::start(), 1 << 20).unwrap()).await;
    let old = state(addr, "pm").await;
    let answers = ask(
        fleetd.socket(),
        &[r#"{"op":"replica_rebuild","agent":"pm"}"#, r#"{"op":"replica_rebuild"}"#],
    )
    .await;
    assert_eq!(answers[0]["epoch"], 1);
    assert_eq!(answers[1]["code"], "invalid");
    let new = state(addr, "pm").await;
    assert_eq!((new.epoch, new.replicated_seq), (Some(1), Seq(0)));
    let after = After { seq: old.replicated_seq, hash: old.last_hash };
    let (status, body) = post(addr, "pm", &batch(&pm, &after, 1 << 20).unwrap()).await;
    assert_eq!((status, refusal(body.clone())), (409, Reject::Behind));
    assert_eq!(body["replicated_seq"], 0);
    let (status, _) = post(addr, "pm", &batch(&pm, &After::start(), 1 << 20).unwrap()).await;
    assert_eq!(status, 200);
    assert_eq!(state(addr, "pm").await.replicated_seq, Seq(4));
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fleetd_raises_replication_lag_once_for_a_silent_agent() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path(), &clock).await;
    let pm = agent(dir.path(), "pm", &clock, 2);
    post(fleetd.agent_addr(), "pm", &batch(&pm, &After::start(), 1 << 20).unwrap()).await;
    clock.advance(Duration::from_secs(180));
    // Supervision may also raise `agent_down` and `exe_api_down` for it.
    let alerts = || {
        let events = fleetd.fleet().write(|db| db.events(Seq(0), 1000)).unwrap();
        let all = events.into_iter().filter_map(|e| e.payload::<Alert>().unwrap());
        all.filter(|a| a.code == "replication_lag").collect::<Vec<_>>()
    };
    for _ in 0..50 {
        if !alerts().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let found = alerts();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].code, "replication_lag");
    // No event is queued: no model call waits, so the text says no contact
    // (daffy-269ecd).
    assert!(
        found[0].text.contains("no contact with fleetd for 3m, 0 events queued"),
        "{}",
        found[0].text
    );
    assert!(!found[0].text.contains("Model calls wait"), "{}", found[0].text);
    fleetd.stop().await;
}

/// fleetd/supervision: the lag watch uses the agent's own
/// `replication.lag_alert`, not the 2 min default.
#[tokio::test(flavor = "multi_thread")]
async fn fleetd_lag_alert_follows_the_agents_definition() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path(), &clock).await;
    let text = "name = \"pm\"\nidentity = \"x\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
                replication.lag_alert = \"5m\"\n";
    let push = serde_json::json!({"op": "def_push", "agent": "pm", "text": text}).to_string();
    let pushed = ask(fleetd.socket(), &[&push]).await;
    assert!(pushed[0].get("code").is_none(), "{pushed:?}");
    let pm = agent(dir.path(), "pm", &clock, 2);
    post(fleetd.agent_addr(), "pm", &batch(&pm, &After::start(), 1 << 20).unwrap()).await;
    let lags = || {
        let events = fleetd.fleet().write(|db| db.events(Seq(0), 1000)).unwrap();
        let all = events.into_iter().filter_map(|e| e.payload::<Alert>().unwrap());
        all.filter(|a| a.code == "replication_lag").count()
    };
    // 3 min is over the default but under this agent's 5 min.
    clock.advance(Duration::from_secs(180));
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(lags(), 0);
    clock.advance(Duration::from_secs(150));
    for _ in 0..50 {
        if lags() > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(lags(), 1);
    fleetd.stop().await;
}

/// agentd/replication.md, "Replica file corrupt": fleetd alerts once, a
/// push gets `db_corrupt`, and `daffy replica rebuild` repairs it.
#[tokio::test(flavor = "multi_thread")]
async fn a_corrupt_replica_raises_replica_corrupt_once() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path(), &clock).await;
    let file = daffy_core::replica::file(fleetd.fleet().data(), "pm");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, vec![0x5a; 8192]).unwrap();
    let corrupt = || {
        let events = fleetd.fleet().write(|db| db.events(Seq(0), 1000)).unwrap();
        let all = events.into_iter().filter_map(|e| e.payload::<Alert>().unwrap());
        all.filter(|a| a.code == "replica_corrupt").collect::<Vec<_>>()
    };
    for _ in 0..50 {
        if !corrupt().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let pm = agent(dir.path(), "pm", &clock, 2);
    let (status, body) =
        post(fleetd.agent_addr(), "pm", &batch(&pm, &After::start(), 1 << 20).unwrap()).await;
    assert_eq!((status, body["code"].as_str()), (500, Some("db_corrupt")), "{body}");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let found = corrupt();
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].text.contains("daffy replica rebuild pm"), "{}", found[0].text);
    let rebuilt = ask(fleetd.socket(), &[r#"{"op":"replica_rebuild","agent":"pm"}"#]).await;
    assert!(rebuilt[0].get("code").is_none(), "{rebuilt:?}");
    let (status, _) =
        post(fleetd.agent_addr(), "pm", &batch(&pm, &After::start(), 1 << 20).unwrap()).await;
    assert_eq!(status, 200);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(corrupt().len(), 1);
    fleetd.stop().await;
}

/// agentd/replication.md, "Lag": an agent in contact whose pushes leave
/// fleetd behind its `agent_seq` lags in time from the first such push.
#[tokio::test(flavor = "multi_thread")]
async fn fleetd_raises_replication_lag_for_an_agent_in_contact_that_lags_in_time() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path(), &clock).await;
    let pm = agent(dir.path(), "pm", &clock, 3);
    let addr = fleetd.agent_addr();
    // One row per push: fleetd has seq 1 of 3.
    let (status, body) = post(addr, "pm", &batch(&pm, &After::start(), 1).unwrap()).await;
    assert_eq!(status, 200, "{body}");
    let at: Accepted = serde_json::from_value(body).unwrap();
    let after = After { seq: at.replicated_seq, hash: at.last_hash };
    let heartbeat =
        Push { events: Vec::new(), blobs: Vec::new(), ..batch(&pm, &after, 1).unwrap() };
    let lags = || {
        let events = fleetd.fleet().write(|db| db.events(Seq(0), 1000)).unwrap();
        let all = events.into_iter().filter_map(|e| e.payload::<Alert>().unwrap());
        all.filter(|a| a.code == "replication_lag").collect::<Vec<_>>()
    };
    tokio::time::sleep(Duration::from_millis(2500)).await;
    for _ in 0..3 {
        clock.advance(Duration::from_secs(50));
        assert_eq!(post(addr, "pm", &heartbeat).await.0, 200);
    }
    for _ in 0..50 {
        if !lags().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let found = lags();
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].text.contains("2 events and 2m behind"), "{}", found[0].text);
    fleetd.stop().await;
}

#[test]
fn the_time_lag_holds_from_the_first_push_that_left_fleetd_behind() {
    use super::ops::{Behind, lag};
    use daffy_core::Timestamp;
    let row = |replicated: u64, agent: u64, contact: i64| daffy_core::replica::ReplicaRow {
        epoch: 1,
        replicated_seq: Seq(replicated),
        last_hash: daffy_core::log::Row::none_hash(),
        last_contact: Timestamp(contact),
        agent_seq: Seq(agent),
    };
    let limit = Duration::from_secs(120);
    assert_eq!(Behind::after(None, &row(5, 5, 0)), None);
    let first = Behind::after(None, &row(1, 3, 0));
    // Still below seq 3, which existed at 0: the bound stays.
    let later = Behind::after(first, &row(2, 9, 100_000));
    assert_eq!(later, first);
    let alert = lag(&row(2, 9, 100_000), later, Timestamp(130_000), limit).unwrap();
    assert!(alert.text.contains("7 events and 2m behind"), "{}", alert.text);
    // Past seq 3: the bound starts again at that push.
    let next = Behind::after(later, &row(3, 9, 120_000));
    assert_ne!(next, later);
    assert!(lag(&row(3, 9, 120_000), next, Timestamp(130_000), limit).is_none());
    // Caught up: only the contact counts.
    assert_eq!(Behind::after(next, &row(9, 9, 125_000)), None);
    // With 0 events queued no model call waits: the text says no contact
    // (daffy-269ecd).
    let silent = lag(&row(9, 9, 0), None, Timestamp(130_000), limit).unwrap();
    assert!(
        silent.text.contains("no contact with fleetd for 2m, 0 events queued"),
        "{}",
        silent.text
    );
    assert!(!silent.text.contains("Model calls wait"), "{}", silent.text);
}

/// A `diverged` to a resend is supervision's `rejected` only when no push
/// is accepted within the race grace: agentd goes on from fleetd's row
/// after a resend that raced a purge.
#[tokio::test(flavor = "multi_thread")]
async fn a_diverged_resend_is_rejected_only_when_no_push_follows() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path(), &clock).await;
    let addr = fleetd.agent_addr();
    let pm = agent(dir.path(), "pm", &clock, 2);
    let (status, body) = post(addr, "pm", &batch(&pm, &After::start(), 1 << 20).unwrap()).await;
    assert_eq!(status, 200, "{body}");
    let at: Accepted = serde_json::from_value(body).unwrap();
    let heartbeat = batch(&pm, &After { seq: at.replicated_seq, hash: at.last_hash }, 1).unwrap();
    // Rows 1-2 at another time: a resend from the start that differs.
    clock.advance(Duration::from_secs(1));
    let x = tempfile::tempdir().unwrap();
    let other = agent(x.path(), "pm", &clock, 2);
    let resend = batch(&other, &After::start(), 1 << 20).unwrap();
    let rejected = async || {
        let v = ask(fleetd.socket(), &[r#"{"op":"fleet_status","agent":"pm"}"#]).await;
        v[0]["rejected"].as_str().map(str::to_owned)
    };
    let (status, body) = post(addr, "pm", &resend).await;
    assert_eq!((status, refusal(body)), (409, Reject::Diverged));
    assert_eq!(rejected().await, None);
    assert_eq!(post(addr, "pm", &heartbeat).await.0, 200);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(rejected().await, None, "a push followed");
    assert_eq!(post(addr, "pm", &resend).await.0, 409);
    let mut found = None;
    for _ in 0..100 {
        found = rejected().await;
        if found.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(found.as_deref(), Some("diverged"));
    fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_that_cannot_be_stated_is_an_error_not_an_empty_state() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fleetd = fleetd(dir.path(), &clock).await;
    let addr = fleetd.agent_addr();
    // `replicas/pm` is a file, so the stat of `replicas/pm/lead.db` fails
    // with ENOTDIR, not NotFound (as root too).
    std::fs::create_dir_all(dir.path().join("replicas")).unwrap();
    std::fs::write(dir.path().join("replicas/pm"), b"").unwrap();
    let url = format!("http://{addr}/v1/replica/state");
    let res = named(reqwest::Client::new().get(url), "pm/lead").send().await.unwrap();
    assert_eq!(res.status(), 500);
    fleetd.stop().await;
}

/// A procedure run's VM pushes each agent call's log under its path, a
/// child of `run-<id>` (`fleetd/procedures.md`, "Data"), while its pass is
/// live, also after the call's result and the run's end.
#[tokio::test(flavor = "multi_thread")]
async fn a_runs_vm_pushes_its_agent_calls_log_under_the_call_path() {
    use daffy_core::procedure::journal::{Call, CallKind, Outcome};
    use daffy_core::procedure::runs;

    use crate::tests::run_fixture::{self, FLEET_VM, VM, from_run};

    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let mut o = options(dir.path(), &clock, features::FEATURES);
    o.settings.proc.fleet_vm = FLEET_VM.into();
    let fleetd = crate::start(o).await.unwrap();
    let fleet = fleetd.fleet().clone();
    run_fixture::run(&fleet);
    let prompt = serde_json::json!({"definition": "pm", "prompt": "p"});
    run_fixture::report(&fleet, &Call::new(1, CallKind::Agent, "review", prompt));
    let path = "run-1/c1-1";
    let mut log =
        Store::create_child(&dir.path().join("c1.agent.db"), path, "run-1", clock.clone()).unwrap();
    log.append(NewEvent::new(EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator })))
        .unwrap();
    let addr = fleetd.agent_addr();
    let send = |vm: &'static str, named: &'static str, push: &Push| {
        let req = reqwest::Client::new()
            .post(format!("http://{addr}/v1/replica"))
            .header("content-type", "application/json")
            .body(serde_json::to_vec(push).unwrap());
        async move {
            let res = from_run(req, vm, named).send().await.unwrap();
            let status = res.status().as_u16();
            (status, serde_json::from_slice::<Value>(&res.bytes().await.unwrap()).unwrap())
        }
    };
    let push = batch(&log, &After::start(), 1 << 20).unwrap();
    assert_eq!(push.agent.parent.as_deref(), Some("run-1"));
    // The script's path, another try, an old pass: no replica.
    for named in ["run-1", "run-1/c1-2", "run-2/c1-1"] {
        let (status, body) = send(VM, named, &push).await;
        assert_eq!((status, refusal(body)), (409, Reject::WrongAgent), "{named}");
    }
    let (status, body) = send("f-r1-pass2", path, &push).await;
    assert_eq!((status, body["code"].as_str()), (409, Some("stale_pass")), "{body}");
    assert!(!dir.path().join("replicas/run-1").exists());

    let (status, body) = send(VM, path, &push).await;
    assert_eq!(status, 200, "{body}");
    assert!(dir.path().join("replicas/run-1/c1-1.db").exists());
    let res =
        from_run(reqwest::Client::new().get(format!("http://{addr}/v1/replica/state")), VM, path)
            .send()
            .await
            .unwrap();
    let state: State = serde_json::from_slice(&res.bytes().await.unwrap()).unwrap();
    assert_eq!(state.replicated_seq, log.last_seq().unwrap());

    // Its tail after the call's result and the run's end.
    fleet
        .write(|db| {
            db.transaction(|tx| {
                Ok(runs::complete(tx, run_fixture::RUN, 1, 1, &Outcome::Ok, None).unwrap())
            })
        })
        .unwrap();
    run_fixture::status(&fleet, "succeeded");
    log.append(NewEvent::new(EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator })))
        .unwrap();
    let ok: Accepted = serde_json::from_value(
        send(VM, path, &batch(&log, &state_after(&state), 1 << 20).unwrap()).await.1,
    )
    .unwrap();
    assert_eq!(ok.replicated_seq, log.last_seq().unwrap());
    fleetd.stop().await;
}

fn state_after(s: &State) -> After {
    After { seq: s.replicated_seq, hash: s.last_hash.clone() }
}
