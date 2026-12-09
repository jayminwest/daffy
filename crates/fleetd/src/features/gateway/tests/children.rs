//! Check 8 end to end (`fleetd/gateway.md`, "Checks", "Tests"): a
//! subsession's own replica, pushed through `/v1/replica`, then its
//! `/v1/tools/call`. A subsession reaches a backend only with a
//! `read_only` tool; a subagent keeps its writes.

use daffy_core::Clock;
use daffy_core::codemode::CallOutcome;
use daffy_core::log::payloads::SubagentStarted;
use daffy_core::proxy::AGENT;

use super::*;

/// A child's log, its open `codemode` step, and how much fleetd has.
pub(super) struct Child {
    path: &'static str,
    log: Store,
    step: Seq,
    after: After,
}

impl Child {
    /// `path`'s log, a child of `pm`, with a `codemode` step open.
    pub(super) fn new(w: &World, path: &'static str) -> Self {
        let file = w.dir.path().join(format!("{}.agent.db", path.replace('/', "-")));
        let clock: Arc<dyn Clock> = w.clock.clone();
        let mut log = Store::create_child(&file, path, "pm", clock).unwrap();
        let s = StepStarted {
            kind: StepKind::Tool {
                name: "codemode".into(),
                call: ToolCall { model_step: Seq(1), tool_use_id: "tu".into() },
            },
            input: json!({"script": "…"}),
            policy: EffectPolicy::Rerun,
            attempt: 1,
        };
        let step =
            log.append(NewEvent::new(EventKind::StepStarted(s)).step(StepLink::This)).unwrap();
        Self { path, log, step, after: After::start() }
    }

    /// Logs call `n` of `tool` and pushes the log as `path` from VM `pm`.
    async fn log_call(&mut self, w: &World, n: u32, tool: &str) {
        let args = json!({});
        let s = GatewayCallStarted {
            step_id: self.step,
            attempt: 1,
            n,
            tool: tool.into(),
            args_hash: args_hash(&args),
            args,
            runtime: "quickjs-A".into(),
        };
        let e = NewEvent::new(EventKind::GatewayCallStarted(s)).step(StepLink::Of(self.step));
        self.log.append(e).unwrap();
        let push = batch(&self.log, &self.after, 1 << 20).unwrap();
        let res = reqwest::Client::new()
            .post(format!("{}/v1/replica", w.addr()))
            .header(SOURCE_VM, "pm")
            .header(AGENT, self.path)
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&push).unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "{}", self.path);
        let ok: Accepted = serde_json::from_slice(&res.bytes().await.unwrap()).unwrap();
        self.after = After { seq: ok.replicated_seq, hash: ok.last_hash };
    }

    /// The logged call `n` of `tool`: its outcome.
    pub(super) async fn call(&mut self, w: &World, n: u32, tool: &str) -> CallOutcome {
        self.log_call(w, n, tool).await;
        self.send(w, n, tool).await
    }

    /// The request of call `n` of `tool`, as `path`: its outcome.
    async fn send(&self, w: &World, n: u32, tool: &str) -> CallOutcome {
        let res = reqwest::Client::new()
            .post(format!("{}/v1/tools/call", w.addr()))
            .header(SOURCE_VM, "pm")
            .header(AGENT, self.path)
            .header("x-daffy-step", self.step.get())
            .header("x-daffy-attempt", 1)
            .header("x-daffy-call", n)
            .header("content-type", "application/json")
            .body(json!({"tool": tool, "args": {}}).to_string())
            .send()
            .await
            .unwrap();
        let got =
            (res.status().as_u16(), serde_json::from_slice(&res.bytes().await.unwrap()).unwrap());
        answer(&got).outcome
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subsession_reaches_a_backend_only_for_reads_and_a_subagent_keeps_its_writes() {
    let mut w = world(|_| {}).await;
    w.grant("github.*");
    let mut sub = Child::new(&w, "pm/sub-12");
    assert_eq!(sub.call(&w, 1, "github.create_issue").await, CallOutcome::Writes);
    assert_eq!(w.fake.calls().len(), 0, "a write of a subsession reaches no backend");
    // The answer is stored: a resend gets it again, with no backend call.
    assert_eq!(sub.send(&w, 1, "github.create_issue").await, CallOutcome::Writes);
    assert_eq!(sub.call(&w, 2, "github.get_me").await, CallOutcome::Ok);
    assert_eq!(w.fake.calls().len(), 1);
    let started = SubagentStarted { name: "lead".into(), definition: "1".into() };
    w.log.append(NewEvent::new(EventKind::SubagentStarted(started))).unwrap();
    w.push().await;
    let mut lead = Child::new(&w, "pm/lead");
    assert_eq!(lead.call(&w, 1, "github.create_issue").await, CallOutcome::Ok);
    assert_eq!(w.fake.calls().len(), 2, "a subagent's write reaches the backend");
    w.fleetd.stop().await;
}
