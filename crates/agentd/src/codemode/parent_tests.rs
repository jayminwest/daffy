//! `core/codemode.md`, "Tests": one script from agentd's side against a
//! fake gateway (axum on 127.0.0.1, as fleetd's gateway feature). The
//! child runs on a thread ([`Launch::Thread`]).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Json, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use daffy_core::codemode::args_hash;
use daffy_core::codemode::gateway::{
    ATTEMPT, Answer, CALL, CALL_PATH, Call, Found, REFUSED, SEARCH_PATH, STEP, Search,
};
use daffy_core::log::payloads::{
    EffectPolicy, GatewayCallStarted, StepKind, StepStarted, ToolCall,
};
use daffy_core::log::{Event, EventKind, NewEvent, StepLink, Store};
use daffy_core::proxy::AGENT;
use daffy_core::step::{Sleep, SleepFuture};
use daffy_core::tools::{Ended, Output, PlainFiles, Registry, StepCtx};
use daffy_core::{FakeClock, Seq};
use serde_json::{Value, json};
use tokio::runtime::Runtime;
use tokio::sync::watch;

use super::RUNTIME;
use super::child::Launch;
use super::gateway::{Gateway, Parts, Reply};
use super::script::{Script, Settings};
use super::tools::{Reach, add_tools};

/// One request as the fake saw it: step, attempt, n, tool.
type Seen = (u64, u32, u32, String);

/// fleetd's gateway. By tool: `t.echo` answers its args, `t.slow` too
/// once a second call is in flight and 100 ms more, `t.refuse` is refused, `t.reject` gets a 400.
#[derive(Default)]
struct Fake {
    seen: Mutex<Vec<Seen>>,
    /// The next this many requests get a 503.
    down: AtomicU32,
    in_flight: AtomicU32,
    most: AtomicU32,
    /// The `x-daffy-agent` of each call and search.
    named: Mutex<Vec<Option<String>>>,
}

impl Fake {
    fn name(&self, headers: &HeaderMap) {
        let named = headers.get(AGENT).and_then(|v| v.to_str().ok()).map(str::to_owned);
        self.named.lock().unwrap().push(named);
    }
}

async fn call(State(fake): State<Arc<Fake>>, headers: HeaderMap, Json(c): Json<Call>) -> Response {
    let num = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    let (step, attempt, n) = (num(STEP), num(ATTEMPT), num(CALL));
    let (Some(step), Some(attempt), Some(n)) = (step, attempt, n) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let narrow = |v: u64| u32::try_from(v).unwrap();
    fake.name(&headers);
    fake.seen.lock().unwrap().push((step, narrow(attempt), narrow(n), c.tool.clone()));
    if fake.down.try_update(Ordering::SeqCst, Ordering::SeqCst, |d| d.checked_sub(1)).is_ok() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    match c.tool.as_str() {
        "t.refuse" => {
            let body = json!({"error": {"message": "kill switch on"}});
            let mut res = (StatusCode::FORBIDDEN, Json(body)).into_response();
            res.headers_mut().insert(REFUSED, HeaderValue::from_static("1"));
            res
        }
        "t.reject" => (StatusCode::BAD_REQUEST, "bad request").into_response(),
        "t.slow" => {
            let now = fake.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            fake.most.fetch_max(now, Ordering::SeqCst);
            // Held until a second call is in flight (5 s at most), so that
            // two overlap on a loaded machine too, then 100 ms more.
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while fake.most.load(Ordering::SeqCst) < 2 && std::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            fake.in_flight.fetch_sub(1, Ordering::SeqCst);
            Json(Answer::ok(c.args)).into_response()
        }
        _ => Json(Answer::ok(c.args)).into_response(),
    }
}

async fn search(
    State(fake): State<Arc<Fake>>,
    headers: HeaderMap,
    Query(s): Query<Search>,
) -> Json<Found> {
    fake.name(&headers);
    Json(Found { text: format!("{}/{}", s.q, s.limit()) })
}

/// Waits a little for real, and moves the fake clock by the whole wait.
struct Nap(Arc<FakeClock>);

impl Sleep for Nap {
    fn sleep(&self, d: Duration) -> SleepFuture<'_> {
        self.0.advance(d);
        Box::pin(tokio::time::sleep(Duration::from_millis(20)))
    }
}

struct H {
    dir: tempfile::TempDir,
    /// Runs the fake and the gateway's requests.
    _rt: Runtime,
    store: Arc<Mutex<Store>>,
    clock: Arc<FakeClock>,
    fake: Arc<Fake>,
    acked: watch::Sender<Seq>,
    gateway: Gateway,
    lines: Arc<Mutex<Vec<String>>>,
    settings: Settings,
}

impl H {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let clock = Arc::new(FakeClock::default());
        let store = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
        let store = Arc::new(Mutex::new(store));
        let fake = Arc::new(Fake::default());
        let app = Router::new()
            .route(CALL_PATH, post(call))
            .route(SEARCH_PATH, get(search))
            .with_state(fake.clone());
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        rt.spawn(async move { axum::serve(listener, app).await });
        let (acked, replicated) = watch::channel(Seq(u64::MAX));
        let lines: Arc<Mutex<Vec<String>>> = Arc::default();
        let sink = lines.clone();
        let parts = Parts {
            replicated,
            store: store.clone(),
            clock: clock.clone(),
            sleep: Arc::new(Nap(clock.clone())),
            stderr: Arc::new(move |l: &str| sink.lock().unwrap().push(l.to_owned())),
            signer: None,
        };
        let gateway = Gateway::new(&url, rt.handle().clone(), parts);
        let settings = Settings {
            timeout: Duration::from_secs(10),
            memory_max: 64 << 20,
            max_calls: 100,
            parallel: 4,
            alert_after: Duration::from_secs(3),
        };
        Self { dir, _rt: rt, store, clock, fake, acked, gateway, lines, settings }
    }

    /// Opens a `codemode` step: its id.
    fn step(&self) -> Seq {
        let kind = StepKind::Tool {
            name: "codemode".into(),
            call: ToolCall { model_step: Seq(1), tool_use_id: "toolu_1".into() },
        };
        let started =
            StepStarted { kind, input: json!({}), policy: EffectPolicy::Rerun, attempt: 1 };
        let event = NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This);
        self.store.lock().unwrap().append(event).unwrap()
    }

    /// Logs `kind` in step `step`.
    fn log(&self, step: Seq, kind: EventKind) {
        self.store.lock().unwrap().append(NewEvent::new(kind).step(StepLink::Of(step))).unwrap();
    }

    fn run(&self, step: Seq, attempt: u32, script: &str) -> Result<Output, Ended> {
        self.run_with(Some(&self.gateway), step, attempt, script)
    }

    fn run_with(
        &self,
        gateway: Option<&Gateway>,
        step_id: Seq,
        attempt: u32,
        script: &str,
    ) -> Result<Output, Ended> {
        let workdir = self.dir.path();
        let ctx =
            StepCtx { step_id, attempt, workdir, clock: self.clock.as_ref(), files: &PlainFiles };
        let (store, launch, settings) = (&self.store, &Launch::Thread, &self.settings);
        Script { store, gateway, launch, settings }.run(script, &ctx)
    }

    fn seen(&self) -> Vec<Seen> {
        self.fake.seen.lock().unwrap().clone()
    }

    fn events(&self, step: Seq) -> Vec<Event> {
        let all = self.store.lock().unwrap().read(..).unwrap();
        all.into_iter().filter(|e| e.step_id == Some(step)).collect()
    }

    /// `(started n, completed n with its outcome)` of the step, in order.
    fn journal(&self, step: Seq) -> Vec<String> {
        let line = |e: Event| match e.kind {
            EventKind::GatewayCallStarted(s) => Some(format!("started {} {}", s.n, s.tool)),
            EventKind::GatewayCallCompleted(c) => Some(format!("completed {} {}", c.n, c.outcome)),
            _ => None,
        };
        self.events(step).into_iter().filter_map(line).collect()
    }
}

fn started(step: Seq, n: u32, tool: &str, args: &Value, runtime: &str) -> EventKind {
    EventKind::GatewayCallStarted(GatewayCallStarted {
        step_id: step,
        attempt: 1,
        n,
        tool: tool.into(),
        args: args.clone(),
        args_hash: args_hash(args),
        runtime: runtime.into(),
    })
}

fn text(out: Result<Output, Ended>) -> String {
    match out {
        Ok(o) => o.text,
        Err(e) => panic!("the script failed: {}", e.text()),
    }
}

fn failed(out: Result<Output, Ended>) -> String {
    match out {
        Err(Ended::Failed(e)) => e.0,
        other => panic!("not Failed: {other:?}"),
    }
}

const TWO: &str = "const a = await execute('t.echo', {x: 1});
    const b = await execute('t.echo', {x: 2});
    console.log('got', a.x, b.x);
    return [a.x + b.x, Math.random(), Date.now()];";

#[test]
fn each_call_is_logged_started_then_completed_and_the_output_is_console_then_return() {
    let h = H::new();
    let step = h.step();
    let out = text(h.run(step, 1, TWO));
    assert!(out.starts_with("got 1 2\nreturn: [3,"), "{out}");
    let s = step.get();
    assert_eq!(h.seen(), [(s, 1, 1, "t.echo".into()), (s, 1, 2, "t.echo".into())]);
    let want = ["started 1 t.echo", "completed 1 ok", "started 2 t.echo", "completed 2 ok"];
    assert_eq!(h.journal(step), want);
    // Each call names the log's agent (M7).
    assert_eq!(*h.fake.named.lock().unwrap(), [Some("pm".to_owned()), Some("pm".to_owned())]);
}

#[test]
fn a_rerun_answers_logged_calls_from_the_journal_with_the_same_output() {
    let h = H::new();
    let step = h.step();
    let first = text(h.run(step, 1, TWO));
    let again = text(h.run(step, 2, TWO));
    assert_eq!(again, first, "invariant 4: byte-identical");
    assert_eq!(h.seen().len(), 2, "invariant 3: no call sent again");
    assert_eq!(h.journal(step).len(), 4);
}

#[test]
fn a_call_in_flight_at_a_crash_is_sent_again_with_its_number_and_not_logged_twice() {
    let h = H::new();
    let step = h.step();
    h.log(step, started(step, 1, "t.echo", &json!({"x": 1}), RUNTIME));
    let out = text(h.run(step, 2, "return (await execute('t.echo', {x: 1})).x;"));
    assert_eq!(out, "return: 1");
    assert_eq!(h.seen(), [(step.get(), 2, 1, "t.echo".into())]);
    assert_eq!(h.journal(step), ["started 1 t.echo", "completed 1 ok"]);
}

#[test]
fn a_replay_that_takes_another_path_stops_with_error_and_sends_nothing() {
    let h = H::new();
    let step = h.step();
    h.log(step, started(step, 1, "t.other", &json!({}), RUNTIME));
    let error = failed(h.run(step, 2, "await execute('t.echo', {});"));
    assert!(error.contains("another path on replay at call 1"), "{error}");
    assert!(error.contains("logged t.other, now t.echo"), "{error}");
    assert_eq!(h.seen(), Vec::<Seen>::new());
    assert_eq!(h.journal(step), ["started 1 t.other", "completed 1 unknown"], "invariant 5");
}

#[test]
fn a_journal_of_another_runtime_is_interrupted_and_sends_nothing() {
    let h = H::new();
    let step = h.step();
    h.log(step, started(step, 1, "t.echo", &json!({}), "old/1"));
    let completed = Answer::ok(json!(1)).completed(step, 1, 5);
    h.log(step, EventKind::GatewayCallCompleted(completed));
    let Err(Ended::Interrupted(text)) = h.run(step, 2, "await execute('t.echo', {});") else {
        panic!("not Interrupted")
    };
    assert!(text.contains("the script runtime changed from old/1"), "{text}");
    assert!(text.contains("1 t.echo ok"), "{text}");
    assert_eq!(h.seen(), Vec::<Seen>::new());
}

#[test]
fn a_runtime_change_closes_the_calls_in_flight_as_unknown() {
    let h = H::new();
    let step = h.step();
    h.log(step, started(step, 1, "t.echo", &json!({}), "old/1"));
    h.log(step, started(step, 2, "t.echo", &json!({"x": 2}), "old/1"));
    h.log(step, EventKind::GatewayCallCompleted(Answer::ok(json!(1)).completed(step, 1, 5)));
    let Err(Ended::Interrupted(text)) = h.run(step, 2, "await execute('t.echo', {});") else {
        panic!("not Interrupted")
    };
    assert!(text.contains("1 t.echo ok, 2 t.echo unknown."), "{text}");
    let want = ["started 1 t.echo", "started 2 t.echo", "completed 1 ok", "completed 2 unknown"];
    assert_eq!(h.journal(step), want, "invariant 5");
    assert_eq!(h.seen(), Vec::<Seen>::new());
}

#[test]
fn a_call_past_max_calls_gets_a_tool_error_and_is_not_sent() {
    let mut h = H::new();
    h.settings.max_calls = 2;
    let step = h.step();
    let script = "for (let i = 0; i < 3; i++) {
        try { await execute('t.echo', {i}); } catch (e) { console.log(e.code, e.message); }
    }";
    let out = text(h.run(step, 1, script));
    assert_eq!(out, "tool_error the script made more than 2 calls. Split the work.");
    assert_eq!(h.seen().len(), 2);
}

#[test]
fn a_refused_call_blocks_the_step_with_the_calls_that_ran() {
    let h = H::new();
    let step = h.step();
    let script = "await execute('t.echo', {}); await execute('t.refuse', {}); return 1;";
    let Err(Ended::Refused { text, reason }) = h.run(step, 1, script) else {
        panic!("not Refused")
    };
    assert_eq!(reason, "kill switch on");
    assert_eq!(text, "blocked by fleetd: kill switch on. Calls that ran: 1 t.echo ok.");
    let want = ["started 1 t.echo", "completed 1 ok", "started 2 t.refuse", "completed 2 unknown"];
    assert_eq!(h.journal(step), want, "invariant 5");
}

#[test]
fn a_rejected_call_fails_the_step_with_fleetds_answer() {
    let h = H::new();
    let step = h.step();
    let error = failed(h.run(step, 1, "await execute('t.reject', {});"));
    assert_eq!(
        error,
        "gateway call 1 failed: fleetd answered HTTP 400: bad request. Calls that ran: none."
    );
}

#[test]
fn with_no_gateway_a_call_fails_and_a_script_with_no_call_runs() {
    let h = H::new();
    let step = h.step();
    let error = failed(h.run_with(None, step, 1, "await execute('t.echo', {});"));
    assert!(error.starts_with("execute needs fleetd's gateway"), "{error}");
    assert_eq!(h.journal(step), Vec::<String>::new());
    assert_eq!(text(h.run_with(None, h.step(), 1, "return 'ok';")), "return: \"ok\"");
}

#[test]
fn at_most_parallel_calls_are_in_flight_and_results_keep_call_order() {
    let mut h = H::new();
    h.settings.parallel = 2;
    let step = h.step();
    let script = "const r = await Promise.all([1, 2, 3, 4].map(i => execute('t.slow', {i})));
        return r.map(x => x.i);";
    assert_eq!(text(h.run(step, 1, script)), "return: [1,2,3,4]");
    assert_eq!(h.fake.most.load(Ordering::SeqCst), 2);
}

#[test]
fn an_unreachable_fleetd_is_retried_with_the_timeout_paused_and_alerted_once() {
    let mut h = H::new();
    h.settings.timeout = Duration::from_millis(300);
    h.fake.down.store(25, Ordering::SeqCst);
    let step = h.step();
    assert_eq!(text(h.run(step, 1, "return (await execute('t.echo', {x: 7})).x;")), "return: 7");
    assert_eq!(h.seen().len(), 26);
    let alerts: Vec<String> = h
        .lines
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.contains("fleetd_unreachable"))
        .cloned()
        .collect();
    assert_eq!(alerts.len(), 1, "{alerts:?}");
}

#[test]
fn a_call_waits_until_fleetd_has_its_started_event_with_the_timeout_paused() {
    let mut h = H::new();
    h.settings.timeout = Duration::from_millis(200);
    h.acked.send_replace(Seq(0));
    let step = h.step();
    std::thread::scope(|s| {
        let run = s.spawn(|| h.run(step, 1, "return (await execute('t.echo', {x: 1})).x;"));
        std::thread::sleep(Duration::from_millis(400));
        assert!(h.seen().is_empty(), "nothing sent before the push");
        let logged = h.events(step).last().unwrap().seq;
        h.acked.send_replace(logged);
        assert_eq!(text(run.join().unwrap()), "return: 1");
    });
    assert_eq!(h.seen().len(), 1);
}

#[test]
fn a_script_past_its_timeout_ends_with_the_calls_that_ran() {
    let mut h = H::new();
    h.settings.timeout = Duration::from_millis(300);
    let step = h.step();
    let error =
        failed(h.run(step, 1, "console.log('a'); await execute('t.echo', {}); while (true) {}"));
    assert!(error.starts_with("a\nerror: timed out after "), "{error}");
    assert!(error.ends_with(". Calls that ran: 1 t.echo ok"), "{error}");
}

#[test]
fn search_tools_gives_fleetds_text_and_both_tools_rerun() {
    let h = H::new();
    let found =
        h.gateway.search(&Search { q: "github issue".into(), limit: Some(3) }, Duration::MAX);
    assert_eq!(found, Reply::Ok(Found { text: "github issue/3".into() }));
    assert_eq!(*h.fake.named.lock().unwrap(), [Some("pm".to_owned())]);
    let def = daffy_core::definition::parse(
        "name = \"pm\"\nrole = \"r\"\nidentity = \"i\"\nmodel = \"m\"\n[provider]\nupstream = \"x\"\n",
    )
    .unwrap();
    let mut registry = Registry::empty();
    let reach = Reach { gateway: None, launch: Launch::Thread };
    add_tools(&mut registry, &def, &h.store, &reach).unwrap();
    for name in ["codemode", "search_tools"] {
        assert_eq!(registry.def(name).unwrap().policy, EffectPolicy::Rerun);
    }
    let ctx = StepCtx {
        step_id: h.step(),
        attempt: 1,
        workdir: h.dir.path(),
        clock: h.clock.as_ref(),
        files: &PlainFiles,
    };
    let tool = registry.get("search_tools").unwrap();
    let error = tool.run(&json!({"query": "x"}), &ctx).unwrap_err().0;
    assert!(error.starts_with("search_tools needs fleetd's gateway"), "{error}");
}
