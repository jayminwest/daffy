//! The gateway through fleetd's real port, with real replicas pushed from
//! agent `Store`s and a fake backend behind the seam (`fleetd/gateway.md`,
//! "Tests"). The MCP wire itself is tested in `mcp/tests`.

mod children;
mod dashboard;
mod fake;
mod fleet;
mod runs;

use std::sync::Arc;
use std::time::Duration;

use daffy_core::codemode::args_hash;
use daffy_core::codemode::gateway::{Answer, Found};
use daffy_core::codemode::grants::Pattern;
use daffy_core::fleet::gateway::backends::Auth;
use daffy_core::fleet::gateway::catalog::{self, Counts};
use daffy_core::fleet::gateway::{Reply, grants};
use daffy_core::fleet::{Actor, SOURCE_VM, supervision};
use daffy_core::log::payloads::{
    EffectPolicy, GatewayCallStarted, StepKind, StepStarted, ToolCall,
};
use daffy_core::log::{EventKind, NewEvent, StepLink, Store};
use daffy_core::replica::{Accepted, After, batch};
use daffy_core::{FakeClock, Seq, Timestamp};
use serde_json::{Value, json};
use tempfile::TempDir;

use self::fake::{Fake, tool};
use super::{refresh, use_backend};
use crate::tests::options;
use crate::tests::socket::ask;
use crate::{Fleetd, Settings, features};

const URL: &str = "https://github-mcp.int.exe.xyz/mcp/";
/// 2026-11-02T14:00:00Z.
const AT_1400: Timestamp = Timestamp(1_793_628_000_000);

struct World {
    dir: TempDir,
    clock: Arc<FakeClock>,
    fleetd: Fleetd,
    fake: Fake,
    log: Store,
    after: After,
    /// The open `codemode` step.
    step: Seq,
}

/// `(status, JSON body)` of one request.
type Got = (u16, Value);

async fn start(
    dir: &TempDir,
    clock: &Arc<FakeClock>,
    fake: &Fake,
    set: impl Fn(&mut Settings),
) -> Fleetd {
    let mut o = options(dir.path(), clock, features::FEATURES);
    o.settings.replica_wait = Duration::from_millis(300);
    set(&mut o.settings);
    let fleetd = crate::start(o).await.unwrap();
    use_backend(fleetd.fleet(), Arc::new(fake.clone()));
    fleetd
}

/// fleetd with agent `pm`, backend `github` refreshed from the fake, and an
/// open `codemode` step in `pm`'s replica.
async fn world(set: impl Fn(&mut Settings)) -> World {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let fake = Fake::github();
    let fleetd = start(&dir, &clock, &fake, set).await;
    let text = "name = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";
    let add = json!({"op": "def_add", "agent": "pm", "text": text}).to_string();
    assert_eq!(ask(fleetd.socket(), &[&add]).await[0]["added"], true);
    let log = Store::create(&dir.path().join("pm.agent.db"), "pm", clock.clone()).unwrap();
    let mut w = World { dir, clock, fleetd, fake, log, after: After::start(), step: Seq(0) };
    w.fleetd
        .fleet()
        .write(|db| db.transaction(|tx| catalog::add_backend(tx, "github", URL, &Actor::Operator)))
        .unwrap();
    let counts = refresh(w.fleetd.fleet(), "github", Actor::Operator).await.unwrap();
    assert_eq!(counts, Counts { tools: 3, added: 3, gone: 0 });
    let s = StepStarted {
        kind: StepKind::Tool {
            name: "codemode".into(),
            call: ToolCall { model_step: Seq(1), tool_use_id: "tu".into() },
        },
        input: json!({"script": "…"}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    w.step = w.log.append(NewEvent::new(EventKind::StepStarted(s)).step(StepLink::This)).unwrap();
    w.push().await;
    w
}

impl World {
    fn addr(&self) -> String {
        format!("http://{}", self.fleetd.agent_addr())
    }

    async fn push(&mut self) {
        loop {
            let push = batch(&self.log, &self.after, 1 << 20).unwrap();
            let done = push.events.is_empty();
            let res = reqwest::Client::new()
                .post(format!("{}/v1/replica", self.addr()))
                .header(SOURCE_VM, "pm")
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&push).unwrap())
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), 200);
            let ok: Accepted = serde_json::from_slice(&res.bytes().await.unwrap()).unwrap();
            self.after = After { seq: ok.replicated_seq, hash: ok.last_hash };
            if done {
                return;
            }
        }
    }

    /// Logs call `n` and pushes it.
    async fn log_call(&mut self, n: u32, tool: &str, args: &Value) {
        let s = GatewayCallStarted {
            step_id: self.step,
            attempt: 1,
            n,
            tool: tool.into(),
            args: args.clone(),
            args_hash: args_hash(args),
            runtime: "quickjs-A".into(),
        };
        let e = NewEvent::new(EventKind::GatewayCallStarted(s)).step(StepLink::Of(self.step));
        self.log.append(e).unwrap();
        self.push().await;
    }

    async fn send(&self, agent: &str, n: u32, tool: &str, args: &Value) -> Got {
        self.send_as(agent, agent, n, tool, args).await
    }

    /// As [`World::send`] from VM `vm`, with `x-daffy-agent: path`.
    async fn send_as(&self, vm: &str, path: &str, n: u32, tool: &str, args: &Value) -> Got {
        let res = reqwest::Client::new()
            .post(format!("{}/v1/tools/call", self.addr()))
            .header(SOURCE_VM, vm)
            .header("x-daffy-agent", path)
            .header("x-daffy-step", self.step.get())
            .header("x-daffy-attempt", 1)
            .header("x-daffy-call", n)
            .header("content-type", "application/json")
            .body(json!({"tool": tool, "args": args}).to_string())
            .send()
            .await
            .unwrap();
        let status = res.status().as_u16();
        (status, serde_json::from_slice(&res.bytes().await.unwrap()).unwrap())
    }

    /// A logged call `n`, then its request.
    async fn call(&mut self, n: u32, tool: &str, args: Value) -> Got {
        self.log_call(n, tool, &args).await;
        self.send("pm", n, tool, &args).await
    }

    async fn search(&self, q: &str) -> String {
        let res = reqwest::Client::new()
            .get(format!("{}/v1/tools/search?q={q}", self.addr()))
            .header(SOURCE_VM, "pm")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        serde_json::from_slice::<Found>(&res.bytes().await.unwrap()).unwrap().text
    }

    fn grant(&self, pattern: &str) {
        let p = Pattern::parse(pattern).unwrap();
        let by = Actor::Dashboard("op@example.com".into());
        self.fleetd
            .fleet()
            .write(|db| db.transaction(|tx| grants::grant(tx, "pm", &p, &by)))
            .unwrap();
    }

    fn revoke(&self, pattern: &str, reason: &str) {
        let p = Pattern::parse(pattern).unwrap();
        let by = Actor::Dashboard("op@example.com".into());
        self.fleetd
            .fleet()
            .write(|db| db.transaction(|tx| grants::revoke(tx, "pm", &p, &by, reason)))
            .unwrap();
    }

    fn state(&self, n: u32) -> String {
        let db = self.fleetd.fleet().reader().unwrap();
        let key = format!("pm/1/{}/{n}", self.step.get());
        db.db()
            .query_row("SELECT state FROM gateway_calls WHERE key = ?1", [key], |r| r.get(0))
            .unwrap()
    }
}

fn answer(got: &Got) -> Answer {
    assert_eq!(got.0, 200, "{}", got.1);
    serde_json::from_value(got.1.clone()).unwrap()
}

fn refused(got: &Got) -> String {
    assert_eq!(got.0, 403, "{}", got.1);
    got.1["error"]["code"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_done_key_answers_its_record_and_never_reaches_the_backend_again() {
    let mut w = world(|_| {}).await;
    w.grant("github.*");
    let args = json!({"owner": "o", "title": "t"});
    let first = answer(&w.call(1, "github.create_issue", args.clone()).await);
    assert_eq!(first, Answer::ok(json!({"tool": "create_issue", "args": args})));
    assert_eq!(w.fake.calls(), [(URL.to_owned(), "create_issue".to_owned(), args.clone())]);
    let key = format!("pm/1/{}/1", w.step.get());
    assert_eq!(w.fake.origins(), [super::Origin { agent: "pm".into(), key }]);
    let again = answer(&w.send("pm", 1, "github.create_issue", &args).await);
    assert_eq!(again, first);
    assert_eq!(w.fake.calls().len(), 1);
    assert_eq!(w.state(1), "done");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_requests_with_one_key_make_one_backend_call() {
    let mut w = world(|_| {}).await;
    w.grant("github.get_me");
    w.fake.close();
    let args = json!({});
    w.log_call(1, "github.get_me", &args).await;
    let first = w.send("pm", 1, "github.get_me", &args);
    let second = async {
        while w.fake.calls().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(w.state(1), "sent");
        let got = w.send("pm", 1, "github.get_me", &args);
        tokio::time::sleep(Duration::from_millis(100)).await;
        w.fake.open();
        got.await
    };
    let (a, b) = tokio::join!(first, second);
    assert_eq!(answer(&a), answer(&b));
    assert_eq!(answer(&a).outcome.as_str(), "ok");
    assert_eq!(w.fake.calls().len(), 1);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_in_flight_when_fleetd_stops_answers_unknown_after_start() {
    let mut w = world(|_| {}).await;
    w.grant("github.*");
    w.fake.close();
    let args = json!({"owner": "o"});
    w.log_call(1, "github.create_issue", &args).await;
    let send = w.send("pm", 1, "github.create_issue", &args);
    let stop = async {
        while w.fake.calls().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        got = send => panic!("answered while the backend holds it: {got:?}"),
        () = stop => {}
    }
    assert_eq!(w.state(1), "sent");
    let World { dir, clock, fleetd, fake, log, after, step } = w;
    fleetd.stop().await;
    let fleetd = start(&dir, &clock, &fake, |_| {}).await;
    let w = World { dir, clock, fleetd, fake, log, after, step };
    assert_eq!(w.state(1), "unknown");
    let got = answer(&w.send("pm", 1, "github.create_issue", &args).await);
    assert_eq!(got.outcome.as_str(), "unknown");
    assert_eq!(
        got.value,
        json!(
            "call 1 (github.create_issue) was interrupted: outcome unknown. Check before you call it again."
        )
    );
    assert_eq!(w.fake.calls().len(), 1);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoke_answers_with_its_time_actor_and_reason_and_others_still_run() {
    let mut w = world(|_| {}).await;
    w.clock.set(AT_1400);
    w.grant("github.*");
    w.revoke("github.delete_repository", "too broad");
    w.clock.set(Timestamp(AT_1400.as_millis() + 5 * 60 * 1000));
    let got = answer(&w.call(1, "github.delete_repository", json!({"repo": "r"})).await);
    assert_eq!(got.outcome.as_str(), "revoked");
    assert_eq!(
        got.value,
        json!(
            "tool github.delete_repository was revoked at 2026-11-02T14:00:00Z by dashboard:op@example.com: too broad"
        )
    );
    assert_eq!(w.fake.calls().len(), 0);
    let ok = answer(&w.call(2, "github.get_me", json!({})).await);
    assert_eq!(ok.outcome.as_str(), "ok");
    let text = w.search("repository").await;
    assert!(
        text.contains("github.delete_repository: revoked at 2026-11-02T14:00:00Z by dashboard:op@example.com: too broad"),
        "{text}"
    );
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ungranted_tool_is_searchable_but_not_callable() {
    let mut w = world(|_| {}).await;
    let text = w.search("issue").await;
    assert!(
        text.starts_with("github.create_issue: not granted. Ask the operator to grant it: daffy tools grant pm github.create_issue\n"),
        "{text}"
    );
    let got = answer(&w.call(1, "github.create_issue", json!({})).await);
    assert_eq!(got.outcome.as_str(), "not_granted");
    let none = answer(&w.call(2, "github.nope", json!({})).await);
    assert_eq!(none.outcome.as_str(), "unknown_tool");
    assert_eq!(w.fake.calls().len(), 0);
    assert_eq!(w.search("zebra").await, "no tools match \"zebra\". Backends: fleet, github.");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_with_no_logged_start_is_refused_not_logged() {
    let mut w = world(|_| {}).await;
    w.grant("github.*");
    let got = w.send("pm", 1, "github.get_me", &json!({})).await;
    assert_eq!(refused(&got), "not_logged");
    // Logged with other args: refused at once.
    w.log_call(2, "github.get_me", &json!({"a": 1})).await;
    let other = w.send("pm", 2, "github.get_me", &json!({"a": 2})).await;
    assert_eq!(refused(&other), "not_logged");
    assert_eq!(w.fake.calls().len(), 0);
    // Another agent's VM, and a request with no call number.
    assert_eq!(w.send("qa", 1, "github.get_me", &json!({})).await.0, 404);
    let bare = reqwest::Client::new()
        .post(format!("{}/v1/tools/call", w.addr()))
        .header(SOURCE_VM, "pm")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(bare.status(), 400);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_naming_another_vms_agent_is_wrong_agent_and_reaches_no_backend() {
    let mut w = world(|_| {}).await;
    w.grant("github.*");
    w.log_call(1, "github.get_me", &json!({})).await;
    for path in ["qa", "qa/sub-12", "pm/x/y"] {
        let got = w.send_as("pm", path, 1, "github.get_me", &json!({})).await;
        assert_eq!(refused(&got), "wrong_agent", "{path}");
    }
    assert_eq!(w.fake.calls().len(), 0);
    let search = reqwest::Client::new()
        .get(format!("{}/v1/tools/search?q=me", w.addr()))
        .header(SOURCE_VM, "pm")
        .header("x-daffy-agent", "qa")
        .send()
        .await
        .unwrap();
    assert_eq!(search.status(), 403);
    answer(&w.send_as("pm", "pm", 1, "github.get_me", &json!({})).await);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_kill_switch_refuses_new_keys_and_a_done_key_still_answers() {
    let mut w = world(|_| {}).await;
    w.grant("github.*");
    let first = answer(&w.call(1, "github.get_me", json!({})).await);
    w.fleetd.fleet().write(|db| supervision::kill(db, &Actor::Operator, "stop")).unwrap();
    assert_eq!(refused(&w.call(2, "github.get_me", json!({})).await), "kill_switch");
    assert_eq!(answer(&w.send("pm", 1, "github.get_me", &json!({})).await), first);
    assert_eq!(w.fake.calls().len(), 1);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_tool_is_gone_after_a_refresh() {
    let mut w = world(|_| {}).await;
    w.grant("github.*");
    w.fake.lists(vec![tool("get_me", "Get the authenticated user.")]);
    let counts = refresh(w.fleetd.fleet(), "github", Actor::Fleetd).await.unwrap();
    assert_eq!(counts, Counts { tools: 1, added: 0, gone: 2 });
    let got = answer(&w.call(1, "github.create_issue", json!({})).await);
    assert_eq!(got.outcome.as_str(), "gone");
    assert!(got.value.as_str().unwrap().contains("is no longer offered by backend github"));
    w.fake.fails_list("connect refused");
    let failed = refresh(w.fleetd.fleet(), "github", Actor::Fleetd).await.unwrap_err();
    assert_eq!(failed.code, "backend");
    assert_eq!(
        refresh(w.fleetd.fleet(), "gitlab", Actor::Fleetd).await.unwrap_err().code,
        "not_found"
    );
    assert_eq!(w.fake.calls().len(), 0);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_backend_is_unknown_and_a_down_one_backend_failed() {
    let mut w = world(|s| s.call_timeout = Duration::from_millis(200)).await;
    w.grant("github.*");
    w.fake.close();
    let slow = answer(&w.call(1, "github.get_me", json!({})).await);
    assert_eq!(slow.outcome.as_str(), "unknown");
    assert_eq!(w.state(1), "unknown");
    w.fake.open();
    w.fake.replies(Some(Reply::NotSent("connection refused".into())));
    let down = answer(&w.call(2, "github.get_me", json!({})).await);
    assert_eq!(down.outcome.as_str(), "backend_failed");
    w.fake.replies(Some(Reply::ToolError("404".into())));
    let err = answer(&w.call(3, "github.get_me", json!({})).await);
    assert_eq!((err.outcome.as_str(), err.value), ("tool_error", json!("404")));
    // fleetd's own backend, with no MCP client, sends nothing.
    super::use_backend(w.fleetd.fleet(), Arc::new(super::backend::NoClient));
    let none = answer(&w.call(4, "github.get_me", json!({})).await);
    assert_eq!(none.outcome.as_str(), "backend_failed");
    w.fleetd.stop().await;
}

/// Given a `github-app` backend, then a call reaches it with the gateway's
/// token and its record is as for any backend (G1): a replay answers the
/// stored result and sends nothing; with no token the call is
/// `backend_failed` and nothing is sent, as with a stored URL outside
/// `github.mcp_hosts` or not `https` (no mint either).
#[tokio::test(flavor = "multi_thread")]
async fn a_github_app_backend_s_calls_carry_the_token_and_keep_their_record() {
    let mut w =
        world(|s| s.github = Some(super::auth::tests::app(&["api.githubcopilot.com"]))).await;
    w.grant("github.*");
    let app = "https://api.githubcopilot.com/mcp/";
    let op = Actor::Operator;
    let set = |w: &World, url: &str| {
        let f = w.fleetd.fleet();
        f.write(|db| {
            db.transaction(|tx| catalog::set_backend(tx, "github", url, Auth::GithubApp, &op))
        })
        .unwrap();
    };
    set(&w, app);
    let fixed = super::auth::tests::Fixed::new("ghs_call");
    super::use_credential(w.fleetd.fleet(), fixed.clone());
    let args = json!({"owner": "o"});
    let first = answer(&w.call(1, "github.create_issue", args.clone()).await);
    assert_eq!(first, Answer::ok(json!({"tool": "create_issue", "args": args})));
    assert_eq!(w.fake.calls(), [(app.to_owned(), "create_issue".to_owned(), args.clone())]);
    assert_eq!(w.fake.bearers().last().cloned().flatten().as_deref(), Some("ghs_call"));
    let again = answer(&w.send("pm", 1, "github.create_issue", &args).await);
    assert_eq!((again, w.fake.calls().len(), fixed.asked()), (first, 1, 1));
    assert_eq!(w.state(1), "done");
    // A stored row outside github.mcp_hosts, or not https, gets nothing.
    for (n, url) in
        [(2, "https://github-mcp.int.exe.xyz/mcp/"), (3, "http://api.githubcopilot.com/mcp/")]
    {
        set(&w, url);
        let refused = answer(&w.call(n, "github.get_me", json!({})).await);
        assert_eq!(refused.outcome.as_str(), "backend_failed");
        assert_eq!((w.fake.calls().len(), fixed.asked()), (1, 1), "{url}: nothing sent, no mint");
    }
    set(&w, app);
    fixed.fail();
    let down = answer(&w.call(4, "github.get_me", json!({})).await);
    assert_eq!(down.outcome.as_str(), "backend_failed");
    assert_eq!(w.fake.calls().len(), 1, "no token: nothing sent");
    assert_eq!(w.state(4), "done");
    w.fleetd.stop().await;
}
