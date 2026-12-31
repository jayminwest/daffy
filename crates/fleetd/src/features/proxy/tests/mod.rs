//! The model proxy through fleetd's real port, with real replicas pushed
//! from agent `Store`s and a fake `llm` upstream (`fleetd/model-proxy.md`,
//! "Tests"). Live behavior (cache hits, the edge header) is `vm-live`'s.

mod attribution;
mod fake;
mod model_key;
mod provider_down;
mod rerun;
mod runs;
mod upstream_error;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use daffy_core::fleet::{Alert, CommandQueued, SOURCE_VM};
use daffy_core::log::payloads::{
    DefinitionLoaded, EffectPolicy, ModelId, ModelInput, StepKind, StepStarted,
};
use daffy_core::log::{EventKind, NewEvent, StepLink, Store};
use daffy_core::procedure::attribution::RunPath;
use daffy_core::replica::{Accepted, After, batch};
use daffy_core::{FakeClock, Hash, Seq};
use reqwest::header::HeaderMap;
use serde_json::{Value, json};
use tempfile::TempDir;

use self::fake::{Answer, Upstream, http, sse, stream};
use crate::tests::socket::ask;
use crate::tests::{options, run_fixture, unused_port};
use crate::{Fleetd, features};

fn def(name: &str, limits: &str) -> String {
    def_on(name, "anthropic", limits)
}

fn def_on(name: &str, upstream: &str, limits: &str) -> String {
    format!(
        "name = \"{name}\"\nidentity = \"x\"\nmodel = \"m4\"\nmax_tokens = 1000\n\
         provider.upstream = \"{upstream}\"\n[limits]\n{limits}"
    )
}

/// A body as no serializer of fleetd's would write it: spacing, escapes,
/// key order and a cache breakpoint that must all survive (R9).
fn body(model: &str, n: u32) -> Vec<u8> {
    body_on(model, n, "anthropic")
}

/// [`body`], pinned to `upstream`.
fn body_on(model: &str, n: u32, upstream: &str) -> Vec<u8> {
    format!(
        "{{ \"model\":\"{model}\" ,\"max_tokens\": 1000,\n \"system\":[{{\"type\":\"text\",\"text\":\"caf\\u00e9 \\\"q\\\" {n}\",\"cache_control\":{{\"type\":\"ephemeral\",\"ttl\":\"1h\"}}}}],  \"stream\":true,\"provider\":{{\"order\":[\"{upstream}\"],\"allow_fallbacks\":false}}}}\n"
    )
    .into_bytes()
}

/// `(agent, status, refused, cost_micros, cache_read)`.
type Row = (String, Option<i64>, Option<String>, Option<i64>, Option<i64>);

struct World {
    dir: TempDir,
    clock: Arc<FakeClock>,
    fleetd: Fleetd,
    up: Upstream,
    logs: HashMap<String, (Store, After)>,
}

/// fleetd with `agents` (name, `[limits]` lines), each with a log that
/// loaded its definition and is replicated.
async fn world(wait: Duration, agents: &[(&str, &str)]) -> World {
    world_at(wait, agents, None).await
}

/// As [`world`], with fleetd's upstream at `upstream` instead of the fake.
async fn world_at(wait: Duration, agents: &[(&str, &str)], upstream: Option<String>) -> World {
    let defs: Vec<(&str, &str, &str)> =
        agents.iter().map(|(name, limits)| (*name, "anthropic", *limits)).collect();
    world_defs(wait, &defs, upstream, Duration::from_mins(2), None).await
}

/// As [`world_at`], with each agent's definition pinned to its own
/// upstream (name, upstream, `[limits]` lines), a
/// `supervision.provider_down_after` of `down_after`, and `model_key` as
/// the model proxy's provider key.
async fn world_defs(
    wait: Duration,
    defs: &[(&str, &str, &str)],
    upstream: Option<String>,
    down_after: Duration,
    model_key: Option<crate::model_key::ModelKey>,
) -> World {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let up = Upstream::start().await;
    let mut o = options(dir.path(), &clock, features::FEATURES);
    o.settings.upstream = upstream.unwrap_or_else(|| up.url.clone());
    o.settings.replica_wait = wait;
    o.settings.provider_down_after = down_after;
    o.settings.model_key = model_key;
    o.settings.proc.fleet_vm = crate::tests::run_fixture::FLEET_VM.into();
    let fleetd = crate::start(o).await.unwrap();
    let mut w = World { dir, clock, fleetd, up, logs: HashMap::new() };
    for &(name, pin, limits) in defs {
        let text = def_on(name, pin, limits);
        let add = json!({"op": "def_add", "agent": name, "text": text}).to_string();
        let added = ask(w.fleetd.socket(), &[&add]).await;
        assert!(added[0].get("code").is_none(), "{added:?}");
        let path = w.dir.path().join(format!("{name}.agent.db"));
        let store = Store::create(&path, name, w.clock.clone()).unwrap();
        w.logs.insert(name.to_owned(), (store, After::start()));
        w.load(name, &text);
        w.push(name).await;
    }
    w
}

impl World {
    fn store(&mut self, agent: &str) -> &mut Store {
        &mut self.logs.get_mut(agent).unwrap().0
    }

    fn load(&mut self, agent: &str, text: &str) {
        let e = DefinitionLoaded { version: "v1".into(), text: text.into() };
        self.store(agent).append(NewEvent::new(EventKind::DefinitionLoaded(e))).unwrap();
    }

    /// A model step's `step_started` for `bytes`, not yet pushed.
    fn step(&mut self, agent: &str, bytes: &[u8]) -> Seq {
        let input = ModelInput {
            model: ModelId("m4".into()),
            reasoning: None,
            request_hash: Hash::of(bytes),
            bytes: bytes.len() as u64,
        };
        let s = StepStarted {
            kind: StepKind::Model,
            input: serde_json::to_value(input).unwrap(),
            policy: EffectPolicy::Rerun,
            attempt: 1,
        };
        let e = NewEvent::new(EventKind::StepStarted(s)).step(StepLink::This);
        self.store(agent).append(e).unwrap()
    }

    /// Pushes `agent`'s log as its VM does: an agent's from its own VM, a
    /// run's agent call's from the run's VM under its path.
    async fn push(&mut self, agent: &str) {
        let addr = self.fleetd.agent_addr();
        let (store, after) = self.logs.get_mut(agent).unwrap();
        loop {
            let push = batch(store, after, 1 << 20).unwrap();
            let done = push.events.is_empty();
            let req = reqwest::Client::new()
                .post(format!("http://{addr}/v1/replica"))
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&push).unwrap());
            let req = if RunPath::parse(agent).is_some() {
                run_fixture::from_run(req, run_fixture::VM, agent)
            } else {
                req.header(SOURCE_VM, agent)
            };
            let res = req.send().await.unwrap();
            assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
            let ok: Accepted = serde_json::from_slice(&res.bytes().await.unwrap()).unwrap();
            *after = After { seq: ok.replicated_seq, hash: ok.last_hash };
            if done {
                return;
            }
        }
    }

    /// A logged and replicated model step, then its call.
    async fn logged_call(&mut self, agent: &str, bytes: &[u8]) -> (u16, HeaderMap, Vec<u8>) {
        let step = self.step(agent, bytes);
        self.push(agent).await;
        self.call(Some(agent), step, bytes).await
    }

    async fn call(
        &self,
        agent: Option<&str>,
        step: Seq,
        bytes: &[u8],
    ) -> (u16, HeaderMap, Vec<u8>) {
        let mut req = reqwest::Client::new()
            .post(format!("http://{}/v1/messages", self.fleetd.agent_addr()))
            .header("content-type", "application/json")
            .header("anthropic-version", "2023-06-01")
            .header("x-openrouter-metadata", "enabled")
            .header("authorization", "Bearer sk-must-not-pass")
            .header("x-other", "drop me")
            .header("x-daffy-step", step.get())
            .body(bytes.to_vec());
        if let Some(a) = agent {
            req = req.header(SOURCE_VM, a);
        }
        let res = req.send().await.unwrap();
        let (status, headers) = (res.status().as_u16(), res.headers().clone());
        (status, headers, res.bytes().await.unwrap().to_vec())
    }

    /// `(agent, status, refused, cost_micros, cache_read)` of each row.
    fn rows(&self) -> Vec<Row> {
        let db = self.fleetd.fleet().reader().unwrap();
        let mut stmt = db
            .db()
            .prepare("SELECT agent, status, refused, cost_micros, cache_read FROM model_calls ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// Waits until the last row has its `duration_ms`: the stream ended.
    async fn settled(&self) {
        for _ in 0..200 {
            let db = self.fleetd.fleet().reader().unwrap();
            let open: i64 = db
                .db()
                .query_row("SELECT COUNT(*) FROM model_calls WHERE duration_ms IS NULL", [], |r| {
                    r.get(0)
                })
                .unwrap();
            if open == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("a model_calls row stays open");
    }

    fn sql(&self, sql: &'static str) {
        self.fleetd.fleet().write(|db| Ok(db.db().execute_batch(sql)?)).unwrap();
    }

    fn resumes(&self) -> Vec<CommandQueued> {
        let db = self.fleetd.fleet().reader().unwrap();
        let events = db.events(Seq(0), 1000).unwrap();
        events.iter().filter_map(|e| e.payload::<CommandQueued>().unwrap()).collect()
    }

    /// The `provider_down` alerts, as `(agent, text)`.
    fn down_alerts(&self) -> Vec<(Option<String>, String)> {
        let db = self.fleetd.fleet().reader().unwrap();
        db.events(Seq(0), 1000)
            .unwrap()
            .into_iter()
            .filter_map(|e| {
                let alert = e.payload::<Alert>().unwrap()?;
                (alert.code == daffy_core::proxy::provider_down::PROVIDER_DOWN)
                    .then_some((e.agent.clone(), alert.text))
            })
            .collect()
    }

    /// The open upstream outages, from `fleet.db`.
    fn outages(&self) -> Vec<daffy_core::proxy::provider_down::Outage> {
        let db = self.fleetd.fleet().reader().unwrap();
        daffy_core::proxy::provider_down::outages(db.db()).unwrap()
    }

    /// Waits until `held` holds: the outage task looks every `OUTAGE_TICK`.
    async fn wait_for(&self, what: &str, mut held: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !held() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

fn code(body: &[u8]) -> String {
    let v: Value = serde_json::from_slice(body).unwrap();
    v["error"]["code"].as_str().unwrap_or_default().to_owned()
}

const WAIT: Duration = Duration::from_secs(2);

#[tokio::test(flavor = "multi_thread")]
async fn the_upstream_gets_the_exact_bytes_and_only_four_headers() {
    let mut w = world(WAIT, &[("pm", "")]).await;
    w.up.respond(sse(0.0125));
    let bytes = body("m4", 1);
    let (status, headers, got) = w.logged_call("pm", &bytes).await;
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&got));
    assert_eq!(headers["content-type"], "text/event-stream");
    assert!(headers.get("x-daffy-upstream").is_none());
    assert_eq!(got, stream(0.0125).into_bytes());
    let seen = w.up.seen.recv().await.unwrap();
    assert_eq!(seen.body, bytes, "byte-identical forward");
    assert_eq!(Hash::of(&seen.body), Hash::of(&bytes));
    assert!(seen.head.starts_with("post /openrouter/v1/messages "), "{}", seen.head);
    for want in [
        "content-type: application/json",
        "anthropic-version: 2023-06-01",
        "x-openrouter-metadata: enabled",
    ] {
        assert!(seen.head.contains(want), "{want}: {}", seen.head);
    }
    for gone in
        ["authorization", "x-daffy-step", "x-other", "x-exedev-source-vm", "sk-must-not-pass"]
    {
        assert!(!seen.head.contains(gone), "{gone}: {}", seen.head);
    }
    w.settled().await;
    assert_eq!(w.rows(), [("pm".into(), Some(200), None, Some(12_500), Some(40))]);
    let db = w.fleetd.fleet().reader().unwrap();
    let (upstream, id, step, hash): (String, String, i64, String) = db
        .db()
        .query_row("SELECT upstream, message_id, step_id, request_hash FROM model_calls", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .unwrap();
    assert_eq!((upstream.as_str(), id.as_str(), step), ("Anthropic", "msg_1", 2));
    assert_eq!(hash, Hash::of(&bytes).to_string());
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_response_streams_before_the_upstream_finishes() {
    let mut w = world(WAIT, &[("pm", "")]).await;
    let whole = sse(0.0);
    let split = whole.len() - 30;
    let gate = Arc::new(tokio::sync::Notify::new());
    w.up.answer(Answer {
        parts: vec![whole[..split].to_vec(), whole[split..].to_vec()],
        gate: Some(gate.clone()),
    });
    let bytes = body("m4", 1);
    let step = w.step("pm", &bytes);
    w.push("pm").await;
    let res = reqwest::Client::new()
        .post(format!("http://{}/v1/messages", w.fleetd.agent_addr()))
        .header(SOURCE_VM, "pm")
        .header("x-daffy-step", step.get())
        .body(bytes)
        .send()
        .await
        .unwrap();
    let mut res = res;
    let mut first = Vec::new();
    while first.len() < 20 {
        first.extend_from_slice(&res.chunk().await.unwrap().unwrap());
    }
    gate.notify_one();
    while let Some(c) = res.chunk().await.unwrap() {
        first.extend_from_slice(&c);
    }
    assert_eq!(first, stream(0.0).into_bytes());
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refusals_reach_nothing_upstream_and_each_has_a_row() {
    let mut w = world(WAIT, &[("pm", "")]).await;
    // Another model than the definition's (M3 test 17).
    let (status, headers, got) = w.logged_call("pm", &body("m3", 1)).await;
    assert_eq!((status, code(&got).as_str()), (403, "model"));
    assert_eq!(headers["x-daffy-refused"], "1");
    assert_eq!(headers["content-type"], "application/json");
    let v: Value = serde_json::from_slice(&got).unwrap();
    assert_eq!(v["type"], "error");
    assert_eq!(v["error"]["type"], "daffy_refused");
    assert!(v["error"]["message"].as_str().unwrap().contains("report this as a bug"), "{v}");
    // A step that the replica has as a tool step, or not at all.
    let step = w.step("pm", &body("m4", 1));
    w.push("pm").await;
    let (status, _, got) = w.call(Some("pm"), Seq(1), &body("m4", 1)).await;
    assert_eq!((status, code(&got).as_str()), (403, "not_logged"));
    // The kill switch, then a hold (checks 2 and 3).
    w.sql("INSERT INTO holds VALUES ('pm', 1, 'r')");
    let (status, _, got) = w.call(Some("pm"), step, &body("m4", 1)).await;
    assert_eq!((status, code(&got).as_str()), (403, "agent_stopped"));
    w.sql("UPDATE fleet_state SET kill_switch = 1");
    let (status, _, got) = w.call(Some("pm"), step, &body("m4", 1)).await;
    assert_eq!((status, code(&got).as_str()), (403, "kill_switch"));
    assert!(w.up.quiet());
    let refused: Vec<_> = w.rows().into_iter().map(|r| (r.1, r.2)).collect();
    let r = |c: &str| (Some(403), Some(c.to_owned()));
    assert_eq!(refused, [r("model"), r("not_logged"), r("agent_stopped"), r("kill_switch")]);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_caller_or_an_unknown_one_gets_no_row() {
    let w = world(WAIT, &[("pm", "")]).await;
    assert_eq!(w.call(None, Seq(1), &body("m4", 1)).await.0, 401);
    assert_eq!(w.call(Some("qa"), Seq(1), &body("m4", 1)).await.0, 404);
    assert_eq!(w.rows(), Vec::<Row>::new());
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_waits_for_the_replica_then_proceeds_or_answers_503() {
    let mut w = world(WAIT, &[("pm", "")]).await;
    w.up.respond(sse(0.0));
    let bytes = body("m4", 1);
    let step = w.step("pm", &bytes);
    // Not pushed: the wait times out, with no x-daffy-upstream.
    let (status, headers, _) = w.call(Some("pm"), step, &bytes).await;
    assert_eq!(status, 503);
    assert!(headers.get("x-daffy-upstream").is_none());
    w.push("pm").await;
    let (status, _, _) = w.call(Some("pm"), step, &bytes).await;
    assert_eq!(status, 200);

    let bytes = body("m4", 2);
    let step = w.step("pm", &bytes);
    w.up.respond(sse(0.0));
    let (store, after) = w.logs.get_mut("pm").unwrap();
    let push = batch(store, after, 1 << 20).unwrap();
    let addr_call = w.call(Some("pm"), step, &bytes);
    let addr = w.fleetd.agent_addr();
    let pusher = async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let res = reqwest::Client::new()
            .post(format!("http://{addr}/v1/replica"))
            .header(SOURCE_VM, "pm")
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&push).unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
    };
    let ((status, headers, _), ()) = tokio::join!(addr_call, pusher);
    assert_eq!(status, 200, "the replica caught up within proxy.replica_wait");
    assert!(headers.get("x-daffy-upstream").is_none());
    w.settled().await;
    let statuses: Vec<_> = w.rows().into_iter().map(|r| (r.1, r.2)).collect();
    assert_eq!(statuses, [(Some(503), None), (Some(200), None), (Some(200), None)]);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn upstream_errors_pass_through_marked_as_upstream() {
    let mut w = world(WAIT, &[("pm", "")]).await;
    w.up.respond(http(
        "529 Overloaded",
        "retry-after: 7\r\ncontent-type: application/json\r\n",
        "{\"type\":\"error\"}",
    ));
    let (status, headers, got) = w.logged_call("pm", &body("m4", 1)).await;
    assert_eq!((status, got.as_slice()), (529, b"{\"type\":\"error\"}".as_slice()));
    assert_eq!(headers["x-daffy-upstream"], "1");
    assert_eq!(headers["retry-after"], "7");
    assert!(headers.get("x-daffy-refused").is_none());
    // A stream that breaks: agentd sees it break; the row has no status.
    let cut = stream(0.5);
    let broken = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        cut.len() + 100,
        cut
    );
    w.up.respond(broken.into_bytes());
    let bytes = body("m4", 2);
    let step = w.step("pm", &bytes);
    w.push("pm").await;
    let res = reqwest::Client::new()
        .post(format!("http://{}/v1/messages", w.fleetd.agent_addr()))
        .header(SOURCE_VM, "pm")
        .header("x-daffy-step", step.get())
        .body(bytes)
        .send()
        .await
        .unwrap();
    assert!(res.bytes().await.is_err(), "agentd sees a broken stream");
    w.settled().await;
    let rows: Vec<_> = w.rows().into_iter().map(|r| (r.1, r.3)).collect();
    assert_eq!(rows, [(Some(529), Some(0)), (None, Some(500_000))]);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upstream_that_cannot_be_reached_is_502_from_upstream() {
    let url = format!("http://127.0.0.1:{}/v1/messages", unused_port());
    let mut w = world_at(WAIT, &[("pm", "")], Some(url)).await;
    let (status, headers, _) = w.logged_call("pm", &body("m4", 1)).await;
    assert_eq!(status, 502);
    assert_eq!(headers["x-daffy-upstream"], "1");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_auto_budget_resumes_once_the_calls_leave_the_window() {
    let mut w = world(WAIT, &[("pm", "daily_cost = \"1\"\nbudget_resume = \"auto\"\n")]).await;
    w.up.respond(sse(1.5));
    assert_eq!(w.logged_call("pm", &body("m4", 1)).await.0, 200);
    w.settled().await;
    let (status, _, got) = w.logged_call("pm", &body("m4", 2)).await;
    assert_eq!((status, code(&got).as_str()), (403, "budget"));
    let v: Value = serde_json::from_slice(&got).unwrap();
    let message = v["error"]["message"].as_str().unwrap();
    assert!(message.contains("$1.50") && message.contains("$1.00"), "{message}");
    assert!(message.contains("budget_resume = \"auto\""), "{message}");
    let alerts = w.fleetd.fleet().reader().unwrap().events(Seq(0), 100).unwrap();
    assert!(alerts.iter().any(|e| e.kind == "alert" && e.agent.as_deref() == Some("pm")));
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(w.resumes().len(), 0);
    w.clock.advance(Duration::from_hours(24));
    // The budget task looks every 500 ms; a loaded host can take seconds.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let resumed = loop {
        let resumed = w.resumes();
        if !resumed.is_empty() || std::time::Instant::now() >= deadline {
            break resumed;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(resumed.len(), 1, "{resumed:?}");
    assert_eq!(resumed[0].op, "resume");
    w.up.respond(sse(0.1));
    assert_eq!(w.logged_call("pm", &body("m4", 3)).await.0, 200);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_operator_budget_and_the_fleet_budget_wait_for_the_operator() {
    let mut w = world(WAIT, &[("pm", "daily_cost = \"1\"\n"), ("b", "")]).await;
    w.up.respond(sse(1.0));
    assert_eq!(w.logged_call("pm", &body("m4", 1)).await.0, 200);
    w.settled().await;
    let (_, _, got) = w.logged_call("pm", &body("m4", 2)).await;
    assert_eq!(code(&got), "budget");
    let set = |usd: Value| json!({"op": "fleet_budget", "usd": usd}).to_string();
    let answers = ask(w.fleetd.socket(), &[&set(json!("0.50")), &set(json!("x"))]).await;
    assert_eq!(answers[0], json!({"old": null, "new": "0.50"}));
    assert_eq!(answers[1]["code"], "invalid");
    let (_, _, got) = w.logged_call("b", &body("m4", 3)).await;
    assert_eq!(code(&got), "fleet_budget");
    w.clock.advance(Duration::from_hours(25));
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(w.resumes().is_empty(), "operator mode never resumes");
    let off = ask(w.fleetd.socket(), &[&set(Value::Null)]).await;
    assert_eq!(off[0], json!({"old": "0.50", "new": null}));
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_closes_the_row_of_a_cut_call() {
    let w = world(WAIT, &[("pm", "")]).await;
    w.sql(
        "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash, bytes)
         VALUES ('pm', 3, 1, 'm4', 'h', 1)",
    );
    let World { dir, clock, fleetd, .. } = w;
    fleetd.stop().await;
    let again = crate::start(options(dir.path(), &clock, features::FEATURES)).await.unwrap();
    let db = again.fleet().reader().unwrap();
    let row: (Option<i64>, Option<i64>) = db
        .db()
        .query_row("SELECT duration_ms, status FROM model_calls", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(row, (Some(0), None));
    again.stop().await;
}
