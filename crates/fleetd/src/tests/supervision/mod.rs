//! The `supervision` feature through the real ports and socket, with a
//! fake `daffy-exe-api` and a fake `notify` (`fleetd/supervision.md`,
//! "Tests"). Nothing reaches a network.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine as _;
use daffy_core::fleet::SOURCE_VM;
use daffy_core::log::payloads::{AlertCode, AlertRaised};
use daffy_core::log::{EventKind, NewEvent, Store};
use daffy_core::replica::{self, After, Replica, batch};
use daffy_core::{Clock, FakeClock};
use serde_json::{Value, json};

use super::options;
use super::socket::ask;
use crate::{Fleetd, features};

mod actions;
mod backlog;
mod disabled_notify;
mod fold;
mod notify;
mod stops;

async fn serve(app: Router) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

/// `daffy-exe-api`: answers each command by its first matching prefix, in
/// ndjson, exit code 0 unless `exits` names one. As exe.dev's exec shell,
/// `ssh <vm> <cmd>` with no absolute path to `cmd` exits 127.
#[derive(Clone, Default)]
struct FakeExe {
    answers: Arc<Mutex<Vec<(String, String)>>>,
    exits: Arc<Mutex<Vec<(String, i64)>>>,
    seen: Arc<Mutex<Vec<String>>>,
}

async fn exec(State(f): State<FakeExe>, headers: HeaderMap, body: String) -> Response {
    assert_eq!(headers["accept"], "application/x-ndjson");
    f.seen.lock().unwrap().push(body.clone());
    let b64 = |t: &str| base64::engine::general_purpose::STANDARD.encode(t);
    let ndjson = |out: &str, err: &str, code: i64| {
        let text = format!(
            "{}\n{}\n{}\n",
            json!({"stdout": b64(out)}),
            json!({"stderr": b64(err)}),
            json!({"exit_code": code})
        );
        (StatusCode::OK, [("content-type", "application/x-ndjson")], text).into_response()
    };
    let words: Vec<&str> = body.split(' ').collect();
    if let ["ssh", _, cmd, ..] = words[..]
        && !cmd.starts_with('/')
    {
        return ndjson("", &format!("sh: {cmd}: not found\n"), 127);
    }
    let found =
        f.answers.lock().unwrap().iter().find(|(p, _)| body.starts_with(p.as_str())).cloned();
    let code = f
        .exits
        .lock()
        .unwrap()
        .iter()
        .find(|(p, _)| body.starts_with(p.as_str()))
        .map_or(0, |e| e.1);
    match found {
        Some((_, answer)) => ndjson(&answer, "", code),
        None => (StatusCode::FORBIDDEN, "command not allowed by token").into_response(),
    }
}

const SYSTEMCTL_SHOW: &str = "ssh pm /run/current-system/sw/bin/systemctl show agentd";

/// How long the fake `notify` waits after it records a push before it
/// answers.
const NOTIFY_LAG: Duration = Duration::from_millis(300);

/// `notify`: as the integration, 400 to a body that is not JSON
/// `{"title", "body"}` or whose body is over [`NOTIFY_MAX`] bytes, and to one
/// that holds `refuse`; `answer` overrides the status of a valid push (a 429
/// or a 403, say); records each push as `title\nbody`; fails while `down`.
#[derive(Clone, Default)]
struct FakeNotify {
    pushes: Arc<Mutex<Vec<String>>>,
    down: Arc<Mutex<bool>>,
    refuse: Arc<Mutex<Option<String>>>,
    answer: Arc<Mutex<Option<u16>>>,
}

/// The real integration refused 4324 bytes and took 1962 (live, 2026-11-07).
const NOTIFY_MAX: usize = 2000;

async fn push(State(f): State<FakeNotify>, headers: HeaderMap, body: String) -> Response {
    if *f.down.lock().unwrap() {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    let json = headers.get("content-type").is_some_and(|v| v == "application/json");
    let v: Value = serde_json::from_str(&body).unwrap_or_default();
    let (Some(title), Some(text), true) = (v["title"].as_str(), v["body"].as_str(), json) else {
        return (StatusCode::BAD_REQUEST, "invalid JSON").into_response();
    };
    let refused = f.refuse.lock().unwrap().as_ref().is_some_and(|r| text.contains(r.as_str()));
    if text.len() > NOTIFY_MAX || refused {
        let answer = r#"{"sent":0,"error":"body exceeds maximum length"}"#;
        return (StatusCode::BAD_REQUEST, answer).into_response();
    }
    if let Some(status) = *f.answer.lock().unwrap() {
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
        return (status, "refused by the fake").into_response();
    }
    f.pushes.lock().unwrap().push(format!("{title}\n{text}"));
    // fleetd records the delivery only after this answer: the lag makes a
    // test that reads it right after the push see that race on every run.
    tokio::time::sleep(NOTIFY_LAG).await;
    StatusCode::OK.into_response()
}

struct World {
    fleetd: Option<Fleetd>,
    clock: Arc<FakeClock>,
    exe: FakeExe,
    notify: FakeNotify,
    exe_url: String,
    notify_url: String,
    http: reqwest::Client,
    dir: tempfile::TempDir,
}

impl World {
    async fn new() -> Self {
        let exe = FakeExe::default();
        // No VMs: their states stay unknown, and exe.dev is up.
        exe.answers.lock().unwrap().push(("ls --json".into(), r#"{"vms":[]}"#.into()));
        let exe_addr =
            serve(Router::new().route("/exec", post(exec)).with_state(exe.clone())).await;
        let notify = FakeNotify::default();
        let n_addr = serve(Router::new().route("/", post(push)).with_state(notify.clone())).await;
        let mut w = Self {
            fleetd: None,
            clock: Arc::new(FakeClock::default()),
            exe,
            notify,
            exe_url: format!("http://{exe_addr}"),
            notify_url: format!("http://{n_addr}/"),
            http: reqwest::Client::new(),
            dir: tempfile::tempdir().unwrap(),
        };
        w.start().await;
        w
    }

    async fn start(&mut self) {
        let mut o = options(self.dir.path(), &self.clock, features::FEATURES);
        o.settings.exe_api_url.clone_from(&self.exe_url);
        o.settings.notify_url.clone_from(&self.notify_url);
        o.settings.vm_poll = Duration::from_millis(100);
        o.settings.replica_wait = Duration::from_millis(50);
        // The dashboard's actions (`actions`) are this feature's routes.
        o.settings.operators = daffy_core::fleet::auth::Operators::full([super::OPERATOR]);
        self.fleetd = Some(crate::start(o).await.unwrap());
    }

    async fn restart(&mut self) {
        self.fleetd.take().unwrap().stop().await;
        self.start().await;
    }

    fn fleetd(&self) -> &Fleetd {
        self.fleetd.as_ref().unwrap()
    }

    async fn op(&self, req: Value) -> Value {
        ask(self.fleetd().socket(), &[&req.to_string()]).await.remove(0)
    }

    async fn def(&self, agent: &str) {
        let text = format!(
            "name = \"{agent}\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n"
        );
        let added = self.op(json!({"op": "def_add", "agent": agent, "text": text})).await;
        assert_eq!(added["added"], true, "{added}");
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}/v1{path}", self.fleetd().agent_addr())
    }

    /// `agent`'s control long-poll with `wait=0`: the commands, or none.
    async fn control(&self, agent: &str) -> Vec<Value> {
        let res = self.http.get(self.url("/control?after=0&wait=0")).header(SOURCE_VM, agent);
        let res = res.send().await.unwrap();
        if res.status() == 204 {
            return Vec::new();
        }
        assert_eq!(res.status(), 200);
        serde_json::from_str(&res.text().await.unwrap()).unwrap()
    }

    async fn ack(&self, agent: &str, id: &Value, seq: u64) -> u16 {
        let body = json!({"id": id, "seq": seq}).to_string();
        let res = self.http.post(self.url("/control/ack")).header(SOURCE_VM, agent);
        let res = res.header("content-type", "application/json").body(body).send().await.unwrap();
        res.status().as_u16()
    }

    /// A model call of `agent`: its status and refusal code, if any.
    async fn call(&self, agent: &str) -> (u16, Option<String>) {
        let res = self.http.post(self.url("/messages")).header(SOURCE_VM, agent);
        let res = res.header("x-daffy-step", "1").body("{}").send().await.unwrap();
        let status = res.status().as_u16();
        let v: Value = serde_json::from_str(&res.text().await.unwrap()).unwrap_or_default();
        (status, v["error"]["code"].as_str().map(str::to_owned))
    }

    fn pushes(&self) -> Vec<String> {
        self.notify.pushes.lock().unwrap().clone()
    }

    async fn alerts(&self) -> Vec<Value> {
        let v = self.op(json!({"op": "fleet_alerts"})).await;
        v["alerts"].as_array().unwrap().clone()
    }
}

/// How long [`until`] waits. The shortest chain a test here waits on is a
/// watch tick (1 s), a pusher tick (500 ms) and notify's answer, and one that
/// follows a failed push adds the pusher's backoff (1 s, doubling to 60 s);
/// a machine running the whole workspace at once (a parallel build,
/// `check:coverage`) stretches every one of them (daffy-6b92).
const WAIT: Duration = Duration::from_secs(30);

async fn until(what: &str, f: impl AsyncFn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !f().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn ops(cmds: &[Value]) -> Vec<&str> {
    cmds.iter().map(|c| c["op"].as_str().unwrap()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_kill_switch_refuses_calls_and_pauses_then_resumes_every_agent() {
    let w = World::new().await;
    w.def("a").await;
    w.def("b").await;
    let v = w.op(json!({"op": "fleet_kill"})).await;
    assert_eq!(v["code"], "invalid", "a kill needs a reason: {v}");
    let v = w.op(json!({"op": "fleet_kill", "reason": "runaway"})).await;
    assert_eq!(v["changed"], true, "{v}");
    assert_eq!(w.call("a").await, (403, Some("kill_switch".into())));
    for agent in ["a", "b"] {
        let cmds = w.control(agent).await;
        assert_eq!(ops(&cmds), ["pause"], "{agent}");
        assert_eq!(cmds[0]["reason"], "kill switch: runaway");
        assert_eq!(w.ack(agent, &cmds[0]["id"], 5).await, 200);
        assert_eq!(w.control(agent).await, Vec::<Value>::new(), "acked once");
    }
    assert_eq!(w.ack("b", &json!(999), 5).await, 404);
    w.op(json!({"op": "fleet_unkill"})).await;
    assert_eq!(ops(&w.control("a").await), ["resume"]);
    let status = w.op(json!({"op": "fleet_status"})).await;
    assert_eq!(status["kill_switch"], false, "{status}");
    let log = w.op(json!({"op": "fleet_log"})).await;
    let kinds: Vec<&str> =
        log["events"].as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap()).collect();
    for k in ["kill_switch_set", "command_queued", "command_applied", "kill_switch_cleared"] {
        assert!(kinds.contains(&k), "{k}: {kinds:?}");
    }
    let only_a = w.op(json!({"op": "fleet_log", "agent": "a"})).await;
    let agents = only_a["events"].as_array().unwrap().iter().all(|e| e["agent"] == "a");
    assert!(agents, "{only_a}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hold_pauses_and_refuses_one_agent_and_a_long_poll_wakes() {
    let w = World::new().await;
    w.def("a").await;
    w.def("b").await;
    let poll = w.http.get(w.url("/control?after=0&wait=5")).header(SOURCE_VM, "a").send();
    let polling = tokio::spawn(poll);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let v = w.op(json!({"op": "fleet_hold", "agent": "a", "reason": "debugging"})).await;
    assert_eq!((v["held"].as_bool(), v["changed"].as_bool()), (Some(true), Some(true)), "{v}");
    let started = Instant::now();
    let res = polling.await.unwrap().unwrap();
    assert_eq!(res.status(), 200);
    assert!(started.elapsed() < Duration::from_secs(2), "the hold woke the long-poll");
    assert_eq!(w.call("a").await, (403, Some("agent_stopped".into())));
    assert_ne!(w.call("b").await.0, 403, "b runs");
    assert_eq!(w.control("b").await, Vec::<Value>::new());
    let one = w.op(json!({"op": "fleet_status", "agent": "a"})).await;
    assert_eq!((one["status"].as_str(), one["held"].as_str()), (Some("held"), Some("debugging")));
    let none = w.op(json!({"op": "fleet_hold", "agent": "zz", "reason": "x"})).await;
    assert_eq!(none["code"], "not_found");
    w.op(json!({"op": "fleet_release", "agent": "a"})).await;
    assert_eq!(ops(&w.control("a").await), ["pause", "resume"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn agentd_that_exits_7_is_failed_with_one_agent_down_alert() {
    let w = World::new().await;
    w.def("pm").await;
    w.control("pm").await;
    w.exe.answers.lock().unwrap().splice(0..0, [
        ("ls --json".into(), r#"{"vms":[{"name":"pm","status":"running"}]}"#.into()),
        (
            SYSTEMCTL_SHOW.into(),
            "ActiveState=failed\nSubState=failed\nResult=exit-code\nNRestarts=5\nExecMainStatus=7\n"
                .into(),
        ),
        ("ssh pm /run/current-system/sw/bin/journalctl -u agentd".into(), "agentd: fleet DB is corrupt\n".into()),
    ]);
    w.clock.advance(Duration::from_secs(91));
    until("one push", async || w.pushes().len() == 1).await;
    let push = &w.pushes()[0];
    assert!(push.starts_with("daffy pm: agent_down\n"), "{push}");
    assert!(push.contains("db_corrupt") && push.contains("daffy restore pm"), "{push}");
    assert!(push.contains("fleet DB is corrupt"), "{push}");
    let one = w.op(json!({"op": "fleet_status", "agent": "pm"})).await;
    assert_eq!(one["status"], "failed", "{one}");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let down = w.alerts().await.into_iter().filter(|a| a["code"] == "agent_down").count();
    assert_eq!(down, 1, "one alert per episode");
    // The VM poll ran too.
    assert!(w.exe.seen.lock().unwrap().iter().any(|c| c == "ls --json"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_added_but_never_heard_from_is_silent_with_no_agent_down() {
    let w = World::new().await;
    w.def("pm").await;
    w.exe.answers.lock().unwrap().splice(
        0..0,
        [
            ("ls --json".into(), r#"{"vms":[{"name":"pm","status":"running"}]}"#.into()),
            (SYSTEMCTL_SHOW.into(), "ActiveState=inactive\nNRestarts=0\n".into()),
        ],
    );
    w.clock.advance(Duration::from_secs(91));
    until("a probe", async || {
        w.exe.seen.lock().unwrap().iter().any(|c| c.starts_with(SYSTEMCTL_SHOW))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let one = w.op(json!({"op": "fleet_status", "agent": "pm"})).await;
    assert_eq!(one["status"], "silent", "{one}");
    assert!(w.alerts().await.iter().all(|a| a["code"] != "agent_down"), "not provisioned yet");
    // Once heard from, a silence is an outage.
    w.control("pm").await;
    w.clock.advance(Duration::from_secs(91));
    until("agent_down", async || w.alerts().await.iter().any(|a| a["code"] == "agent_down")).await;
}

/// `pm`'s replica with one `alert_raised poisoned`.
fn poisoned(data: &Path, clock: &Arc<FakeClock>) {
    let dir = tempfile::tempdir().unwrap();
    let mut log = Store::create(&dir.path().join("pm.db"), "pm", clock.clone()).unwrap();
    let a =
        AlertRaised { code: AlertCode::Poisoned, text: "step 3 poisoned after 3 attempts".into() };
    log.append(NewEvent::new(EventKind::AlertRaised(a))).unwrap();
    let file = replica::file(data, "pm");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut replica = Replica::create(&file, 1, clock.clone()).unwrap();
    replica.accept("pm", &batch(&log, &After::start(), 1 << 20).unwrap()).unwrap();
}

/// `w`'s `poisoned` alert row, if the watch has copied it into `fleet.db`.
/// The row is read by its code, not by its position: another source's alert
/// (a `disk_low` of the fleet VM, say) is no part of this test's state.
async fn alert_row(w: &World) -> Option<Value> {
    let alerts = w.alerts().await;
    alerts.into_iter().find(|a| a["code"] == "poisoned")
}

/// The state of that row's delivery, if the pusher has handled it.
async fn delivery_state(w: &World) -> Option<Value> {
    alert_row(w).await.map(|a| a["delivery"]["state"].clone())
}

/// Raises one alert of `pm` in `w`'s fleet DB, as another source would.
fn raise(w: &World, code: &str, text: &str) {
    let fleet = w.fleetd().fleet().clone();
    fleet
        .write(|db| daffy_core::fleet::supervision::alerts::raise(db, Some("pm"), code, text))
        .unwrap();
}

/// A replica alert notify could not take is pushed once when notify is back,
/// and a restart neither pushes nor copies it again (invariant 3 and the push
/// cursor). No wait here is as long as the pusher's backoff: a failed push is
/// retried with backoff, 1 s doubling to 60 s, so how far it had grown would
/// depend on how many tries the machine load let the pusher make before the
/// test cleared the outage (daffy-6b92).
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_alert_is_pushed_once_also_across_a_restart() {
    let mut w = World::new().await;
    w.def("pm").await;
    *w.notify.down.lock().unwrap() = true;
    poisoned(w.dir.path(), &w.clock);
    until("a failed push", async || delivery_state(&w).await == Some(json!("failed"))).await;
    assert_eq!(w.pushes(), Vec::<String>::new(), "notify is down");
    let failed = alert_row(&w).await.unwrap();
    let d = &failed["delivery"];
    assert_eq!(d["error"], "notify answered 502:", "the error is recorded, not dropped");
    // notify stays down across the restart, so the pusher of the old fleetd
    // has no push in flight; the new one looks at once and starts at the
    // shortest backoff, so the retry after notify is back is one backoff away
    // rather than the one the tries before the restart had grown to.
    w.restart().await;
    *w.notify.down.lock().unwrap() = false;
    // The recorder has the push before fleetd has its answer and record.
    until("the record", async || delivery_state(&w).await == Some(json!("pushed"))).await;
    assert_eq!(w.pushes(), ["daffy pm: poisoned\nstep 3 poisoned after 3 attempts"]);
    let a = alert_row(&w).await.unwrap();
    assert_eq!((a["actor"].as_str(), a["agent_seq"].as_u64()), (Some("agent:pm"), Some(1)));
    assert_eq!(
        (&a["delivery"]["state"], &a["delivery"]["error"]),
        (&json!("pushed"), &Value::Null)
    );
    assert!(a["delivery"]["tries"].as_u64() >= Some(2));
    // A second restart pushes nothing again, and copies the replica's alert
    // once: the pusher walks the rows in seq order, so the alert raised after
    // the restart is pushed only past the row before it, and a second push of
    // that row would come first.
    w.restart().await;
    raise(&w, "budget", "after the restart");
    until("the next push", async || w.pushes().len() == 2).await;
    let pushes = w.pushes();
    assert_eq!(pushes.len(), 2, "{pushes:?}");
    assert_eq!(pushes[0], "daffy pm: poisoned\nstep 3 poisoned after 3 attempts");
    assert_eq!(pushes[1], "daffy pm: budget\nafter the restart");
    let rows = w.alerts().await.into_iter().filter(|a| a["code"] == "poisoned").count();
    assert_eq!(rows, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_code_twice_within_alert_quiet_is_two_rows_and_one_push() {
    let w = World::new().await;
    w.def("pm").await;
    let fleet = w.fleetd().fleet().clone();
    for text in ["first", "second"] {
        let raise = |db: &mut _| {
            daffy_core::fleet::supervision::alerts::raise(db, Some("pm"), "budget", text)
        };
        fleet.write(raise).unwrap();
    }
    let states = async || -> Vec<Value> {
        w.alerts().await.iter().map(|a| a["delivery"]["state"].clone()).collect()
    };
    // The pusher handles the rows in seq order: once neither is pending it
    // is past both, so no push can follow.
    until("two rows handled", async || !states().await.contains(&json!("pending"))).await;
    assert_eq!(states().await, [json!("pushed"), json!("quiet")]);
    assert_eq!(w.pushes(), ["daffy pm: budget\nfirst"]);
}

/// A push that arrived but whose record failed (`fleet.db` refuses the
/// cursor write) is recorded again, not pushed again.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_record_of_a_push_is_tried_again_without_a_second_push() {
    let w = World::new().await;
    w.def("pm").await;
    let fleet = w.fleetd().fleet().clone();
    let sql = |q: &'static str| {
        fleet.write(|db| Ok(db.db().execute_batch(q)?)).unwrap();
    };
    sql("CREATE TRIGGER refuse BEFORE UPDATE ON alert_cursor
         BEGIN SELECT RAISE(ABORT, 'refused'); END");
    fleet
        .write(|db| daffy_core::fleet::supervision::alerts::raise(db, Some("pm"), "budget", "t"))
        .unwrap();
    until("the push", async || w.pushes().len() == 1).await;
    tokio::time::sleep(Duration::from_millis(2000)).await;
    assert_eq!(w.pushes().len(), 1, "the record is retried, not the push");
    let state = async || w.alerts().await[0]["delivery"].clone();
    assert_eq!(state().await["state"], "pending", "not recorded yet");
    sql("DROP TRIGGER refuse");
    until("recorded", async || state().await["state"] == "pushed").await;
    assert_eq!(state().await["tries"], 1);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(w.pushes(), ["daffy pm: budget\nt"]);
}

/// `exe_api_down` goes through `supervision::raise_every`: an outage that
/// comes back within `supervision.alert_quiet` writes no second row.
#[tokio::test(flavor = "multi_thread")]
async fn a_flapping_exe_api_raises_exe_api_down_once_per_alert_quiet() {
    let w = World::new().await;
    let rows =
        async || w.alerts().await.into_iter().filter(|a| a["code"] == "exe_api_down").count();
    let ls = || w.exe.seen.lock().unwrap().iter().filter(|c| *c == "ls --json").count();
    let outage = async || {
        let answers = w.exe.answers.lock().unwrap().drain(..).collect::<Vec<_>>();
        let n = ls();
        until("a failed ls", async || ls() > n + 1).await;
        *w.exe.answers.lock().unwrap() = answers;
        let n = ls();
        until("an answered ls", async || ls() > n + 1).await;
    };
    outage().await;
    until("the first row", async || rows().await == 1).await;
    outage().await;
    assert_eq!(rows().await, 1, "within alert_quiet");
    w.clock.advance(Duration::from_mins(11));
    outage().await;
    until("the second row", async || rows().await == 2).await;
}

/// Another feature's call of `daffy-exe-api` (the files page's) goes
/// through the watch's own `exe_api`: one row per outage, an answer ends
/// it, and the next failure after `alert_quiet` is a new one.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_another_feature_notes_raises_exe_api_down_once_per_outage() {
    let w = World::new().await;
    let fleet = w.fleetd().fleet().clone();
    let rows =
        async || w.alerts().await.into_iter().filter(|a| a["code"] == "exe_api_down").count();
    features::supervision::note_exe_api(&fleet, false).await;
    assert_eq!(rows().await, 1, "the first failure of an outage");
    features::supervision::note_exe_api(&fleet, false).await;
    assert_eq!(rows().await, 1, "one outage is one row");
    features::supervision::note_exe_api(&fleet, true).await;
    features::supervision::note_exe_api(&fleet, false).await;
    assert_eq!(rows().await, 1, "within alert_quiet");
    w.clock.advance(Duration::from_mins(11));
    features::supervision::note_exe_api(&fleet, true).await;
    features::supervision::note_exe_api(&fleet, false).await;
    until("the second row", async || rows().await == 2).await;
}

/// A probe that ran and exited non-zero (the VM is stopping) is not an
/// outage of `daffy-exe-api`.
#[tokio::test(flavor = "multi_thread")]
async fn a_probe_that_exits_non_zero_raises_no_exe_api_down() {
    let w = World::new().await;
    w.def("pm").await;
    w.control("pm").await;
    w.exe.answers.lock().unwrap().insert(0, (SYSTEMCTL_SHOW.into(), String::new()));
    w.exe.exits.lock().unwrap().push((SYSTEMCTL_SHOW.into(), 255));
    w.clock.advance(Duration::from_secs(91));
    until("a probe", async || {
        w.exe.seen.lock().unwrap().iter().any(|c| c.starts_with(SYSTEMCTL_SHOW))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let one = w.op(json!({"op": "fleet_status", "agent": "pm"})).await;
    assert_eq!(one["status"], "silent", "{one}");
    assert!(w.alerts().await.iter().all(|a| a["code"] != "exe_api_down"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_status_view_names_the_upstream_of_the_latest_call_that_reported_one() {
    let w = World::new().await;
    w.def("pm").await;
    let now = w.clock.now().as_millis();
    let insert = |reported: Option<&str>, at: i64| {
        w.fleetd()
            .fleet()
            .write(|db| {
                db.db().execute(
                    "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash,
                                              bytes, upstream)
                     VALUES ('pm', 1, ?1, 'm', 'h', 1, ?2)",
                    rusqlite::params![at, reported],
                )?;
                Ok(())
            })
            .unwrap();
    };
    insert(Some("Anthropic"), now - 2_000);
    insert(Some("Bedrock"), now - 1_000);
    insert(None, now);
    let one = w.op(json!({"op": "fleet_status", "agent": "pm"})).await;
    assert_eq!(one["upstream"], "Bedrock", "{one}");
    let all = w.op(json!({"op": "fleet_status"})).await;
    assert_eq!(all["agents"][0]["upstream"], "Bedrock", "{all}");
    // No call in the last 24 h: the field is left out, as before.
    w.clock.advance(Duration::from_hours(25));
    let old = w.op(json!({"op": "fleet_status", "agent": "pm"})).await;
    assert!(old.get("upstream").is_none(), "{old}");
}
