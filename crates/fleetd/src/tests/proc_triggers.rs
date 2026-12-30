//! The event triggers and notify (`fleetd/procedures.md`, "Trigger URL",
//! "Triggers", "Notify") on a fleetd with a fake exe.dev `/exec` and a fake
//! `notify` integration.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::routing::post;
use daffy_core::FakeClock;
use daffy_core::fleet::{Actor, Alert};
use serde_json::{Value, json};

use super::procedure_vms::{FakeExe, serve};
use super::socket::ask;
use super::{add_agent, options};
use crate::features::procedures::{FEATURE as PROCEDURES, RUNS};
use crate::{Feature, Fleetd, features};

const FEATURES: &[Feature] = &[
    features::base::FEATURE,
    features::definitions::FEATURE,
    PROCEDURES,
    RUNS,
    features::inbound::FEATURE,
    features::procedure_vms::FEATURE,
    features::proc_runner::FEATURE,
    features::proc_triggers::FEATURE,
    // The alert pusher sends a run's operator push (daffy-c785a4).
    features::supervision::FEATURE,
];

#[derive(Clone, Default)]
struct Pushes(Arc<Mutex<Vec<String>>>);

async fn push(State(p): State<Pushes>, body: String) -> &'static str {
    let v: Value = serde_json::from_str(&body).unwrap_or_default();
    p.0.lock().unwrap().push(format!("{}\n{}", v["title"], v["body"]));
    "ok"
}

struct World {
    fleetd: Fleetd,
    pushes: Pushes,
    http: reqwest::Client,
    _exe: FakeExe,
    _dir: tempfile::TempDir,
}

fn text(name: &str, extra: &str) -> String {
    format!(
        "export const meta = {{ name: \"{name}\", {extra} }};\n\
         export default async function (input) {{ return 1; }}\n"
    )
}

impl World {
    async fn new(url_rate: u32) -> Self {
        let exe = FakeExe::default();
        let pushes = Pushes::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let n_addr = listener.local_addr().unwrap();
        let app = Router::new().route("/", post(push)).with_state(pushes.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let dir = tempfile::tempdir().unwrap();
        let mut o = options(&dir.path().join("data"), &Arc::new(FakeClock::default()), FEATURES);
        std::fs::create_dir(&o.data).unwrap();
        o.settings.notify_url = format!("http://{n_addr}/");
        o.settings.dashboard_url = "https://dash".into();
        let p = &mut o.settings.proc;
        (p.enable, p.exe_proc_url, p.fleet_vm) = (true, serve(&exe).await, "f".into());
        (p.image, p.build, p.sweep_every) = ("img".into(), "b".into(), Duration::from_hours(1));
        (p.max_body, p.url_rate) = (64, url_rate);
        let fleetd = crate::start(o).await.unwrap();
        add_agent(&fleetd, "pm").await;
        Self { fleetd, pushes, http: reqwest::Client::new(), _exe: exe, _dir: dir }
    }

    async fn op(&self, request: Value) -> Value {
        ask(self.fleetd.socket(), &[&request.to_string()]).await.remove(0)
    }

    async fn add(&self, name: &str, extra: &str) {
        let v = self.op(json!({ "op": "proc_add", "name": name, "text": text(name, extra) })).await;
        assert_eq!(v["version"], 1, "{v}");
    }

    /// `POST /proc/<name>` on the public port: status and body.
    async fn hook(&self, name: &str, token: &str, body: &str) -> (u16, Value) {
        let url = format!("http://{}/proc/{name}", self.fleetd.public_addr());
        let res = self
            .http
            .post(url)
            .bearer_auth(token)
            .header("content-type", "application/json")
            .body(body.to_owned())
            .send()
            .await
            .unwrap();
        let status = res.status().as_u16();
        (status, serde_json::from_str(&res.text().await.unwrap()).unwrap_or(Value::Null))
    }

    async fn run(&self, run: u64) -> Value {
        self.op(json!({ "op": "proc_status", "run": run })).await["run"].clone()
    }

    async fn until(&self, what: &str, ok: impl AsyncFn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ok().await {
            assert!(Instant::now() < deadline, "timed out: {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn rows(&self, kind: &str) -> Vec<Value> {
        let db = self.fleetd.fleet().reader().unwrap();
        let all = db.events(daffy_core::Seq(0), 10_000).unwrap();
        all.into_iter()
            .filter(|e| e.kind == kind)
            .map(|e| serde_json::from_str(&e.payload).unwrap())
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_curl_with_a_token_starts_a_run_with_the_body_and_strangers_learn_nothing() {
    let w = World::new(60).await;
    w.add("ci", "trigger: { url: true }").await;
    let t = w.op(json!({ "op": "proc_token_add", "name": "ci" })).await;
    let token = t["token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("dfp_"), "{t}");
    let (code, v) = w.hook("ci", &token, "{\"sha\":\"abc\"}").await;
    assert_eq!((code, &v["run"]), (202, &json!(1)), "{v}");
    let r = w.run(1).await;
    assert_eq!(
        (r["trigger"].as_str(), r["input"]["body"].as_str()),
        (Some("url"), Some("{\"sha\":\"abc\"}"))
    );
    assert_eq!(r["input"]["trigger"]["content_type"], "application/json");
    // A bad token, an unknown name and a revoked token: one answer.
    let bad = w.hook("ci", "dfp_nope", "{}").await;
    let unknown = w.hook("nope", &token, "{}").await;
    assert_eq!(bad, (401, json!({ "error": "unauthorized" })));
    assert_eq!(unknown, bad);
    let prefix = t["prefix"].as_str().unwrap();
    w.op(json!({ "op": "proc_token_rm", "name": "ci", "prefix": prefix })).await;
    assert_eq!(w.hook("ci", &token, "{}").await, bad);
    let ls = w.op(json!({ "op": "proc_token_ls", "name": "ci" })).await;
    assert!(ls["tokens"][0]["revoked_at"].is_i64(), "{ls}");
    assert!(!ls.to_string().contains(&token), "the text is shown once");
    let t2 = w.op(json!({ "op": "proc_token_add", "name": "ci" })).await;
    let token2 = t2["token"].as_str().unwrap();
    assert_eq!(w.hook("ci", token2, &"x".repeat(65)).await.0, 413);
    let refused = w.rows("proc_url_refused");
    assert_eq!(refused.len(), 3, "unauthorized once per name and quiet, then 413: {refused:?}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_trigger_url_is_rate_limited_and_off_without_url_true() {
    let w = World::new(2).await;
    w.add("off", "").await;
    let t = w.op(json!({ "op": "proc_token_add", "name": "off" })).await;
    let token = t["token"].as_str().unwrap();
    assert_eq!(w.hook("off", token, "{}").await.0, 404);
    assert_eq!(w.hook("off", token, "{}").await.0, 404);
    let (code, v) = w.hook("off", token, "{}").await;
    assert_eq!((code, v), (429, json!({ "error": "rate_limited" })));
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_alert_starts_a_run_and_its_end_notifies_the_agent_and_the_operator() {
    let w = World::new(60).await;
    w.add(
        "triage",
        "trigger: { fleet: [{ kind: \"alert\", code: \"agent_down\" }] }, \
         notify: { cancelled: [\"agent:pm\", \"operator\"] }",
    )
    .await;
    let alert = Alert { code: "agent_down".into(), text: "pm is down".into(), seq: None };
    w.fleetd.fleet().write(|db| db.append(&Actor::Fleetd, Some("pm"), &alert)).unwrap();
    w.until("a fleet run", async || w.run(1).await["trigger"] == "fleet").await;
    let r = w.run(1).await;
    assert_eq!(r["input"]["event"]["payload"]["code"], "agent_down");
    assert_eq!(r["input"]["event"]["agent"], "pm");
    w.op(json!({ "op": "proc_cancel", "run": 1, "reason": "enough" })).await;
    let runs = || {
        let all = w.pushes.0.lock().unwrap().clone();
        all.into_iter().filter(|p| p.starts_with("\"daffy proc ")).collect::<Vec<_>>()
    };
    w.until("the push", async || !runs().is_empty()).await;
    let pushed = runs();
    assert_eq!(pushed.len(), 1);
    assert!(pushed[0].starts_with("\"daffy proc triage: cancelled\""), "{pushed:?}");
    assert!(pushed[0].contains("https://dash/runs/1"), "{pushed:?}");
    let db = w.fleetd.fleet().reader().unwrap();
    let items = daffy_core::fleet::inbound::pending(db.db(), "pm", 10).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(
        (items[0].family.as_str(), &items[0].event["status"]),
        ("procedure", &json!("cancelled"))
    );
    w.fleetd.stop().await;
}
