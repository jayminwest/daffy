use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use daffy_core::codemode::args_hash;
use daffy_core::codemode::gateway::{ATTEMPT, Answer, CALL, Call, STEP};
use daffy_core::log::payloads::{
    EffectPolicy, GatewayCallStarted, StepKind, StepStarted, ToolCall,
};
use daffy_core::log::{EventKind, NewEvent, StepLink, Store};
use daffy_core::replica::{After, Replica, batch};
use daffy_core::{Clock, Seq};
use serde_json::{Value, json};

use super::*;

struct Fx {
    _dir: tempfile::TempDir,
    agent: Store,
    replica: Shared,
    gateway: Arc<Gateway>,
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(daffy_core::SystemClock);
    let agent = Store::create(&dir.path().join("agent.db"), CALLER, clock.clone()).unwrap();
    let replica = Replica::create(&dir.path().join("replica.db"), 1, clock).unwrap();
    let gateway = Gateway::start(dir.path()).unwrap();
    Fx { _dir: dir, agent, replica: Arc::new(Mutex::new(Some(replica))), gateway }
}

impl Fx {
    /// A `codemode` step with `calls` logged, replicated.
    fn step(&mut self, calls: &[(&str, Value)]) -> Seq {
        let s = StepStarted {
            kind: StepKind::Tool {
                name: "codemode".into(),
                call: ToolCall { model_step: Seq(1), tool_use_id: "c1".into() },
            },
            input: json!({"script": ""}),
            policy: EffectPolicy::Rerun,
            attempt: 1,
        };
        let e = NewEvent::new(EventKind::StepStarted(s)).step(StepLink::This);
        let step = self.agent.append(e).unwrap();
        for (n, (tool, args)) in (1..).zip(calls) {
            let s = GatewayCallStarted {
                step_id: step,
                attempt: 1,
                n,
                tool: (*tool).into(),
                args: args.clone(),
                args_hash: args_hash(args),
                runtime: "test".into(),
            };
            let e = NewEvent::new(EventKind::GatewayCallStarted(s)).step(StepLink::Of(step));
            self.agent.append(e).unwrap();
        }
        let push = batch(&self.agent, &After::start(), 1 << 20).unwrap();
        hold(&self.replica).as_mut().unwrap().accept(CALLER, &push).unwrap();
        step
    }

    fn call(&self, step: Seq, n: u32, tool: &str, args: Value) -> Response {
        let headers: BTreeMap<&str, String> =
            [(STEP, step.get().to_string()), (ATTEMPT, "1".into()), (CALL, n.to_string())].into();
        let body = serde_json::to_vec(&Call { tool: tool.into(), args }).unwrap();
        self.gateway.call(&self.replica, &|name| headers.get(name).cloned(), &body)
    }
}

fn answer((status, body): Response) -> Answer {
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

#[test]
fn a_logged_call_reaches_the_backend_once_and_a_resend_gets_its_stored_answer() {
    let mut fx = fx();
    let add = json!({"a": 1, "b": 2});
    let fail = json!({"why": "on purpose"});
    let step = fx.step(&[("kill.add", add.clone()), ("kill.fail", fail.clone())]);
    assert_eq!(answer(fx.call(step, 1, "kill.add", add.clone())), Answer::ok(json!(3)));
    assert_eq!(answer(fx.call(step, 1, "kill.add", add)), Answer::ok(json!(3)));
    let failed = answer(fx.call(step, 2, "kill.fail", fail));
    assert_eq!((failed.outcome.as_str(), failed.value), ("tool_error", json!("on purpose")));
    let seen = hold(&fx.gateway.seen);
    let keys: Vec<&str> = seen.sent.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, [format!("kill/1/{step}/1"), format!("kill/1/{step}/2")]);
    assert_eq!(seen.arrivals.len(), 3);
    assert_eq!(seen.errors, Vec::<String>::new());
}

#[test]
fn a_call_before_its_gateway_call_started_is_refused_and_breaks_invariant_1() {
    let mut fx = fx();
    let step = fx.step(&[]);
    let (status, body) = fx.call(step, 1, "kill.echo", json!({"text": "x"}));
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("not_logged"), "{body}");
    *hold(&fx.replica) = None;
    assert_eq!(fx.call(step, 1, "kill.echo", json!({"text": "x"})).0, 403);
    let seen = hold(&fx.gateway.seen);
    assert_eq!(seen.errors.len(), 2, "{:?}", seen.errors);
    assert!(seen.errors.iter().all(|e| e.starts_with("codemode invariant 1")));
    assert_eq!(seen.sent, Vec::<Sent>::new());
}

#[test]
fn a_call_with_another_tool_than_logged_is_refused_and_a_bad_request_gets_400() {
    let mut fx = fx();
    let step = fx.step(&[("kill.add", json!({"a": 1, "b": 1}))]);
    assert_eq!(fx.call(step, 1, "kill.echo", json!({"text": "x"})).0, 403);
    let none = fx.gateway.call(&fx.replica, &|_| None, b"{}");
    assert_eq!(none.0, 400);
    let headers: BTreeMap<&str, String> =
        [(STEP, "1".into()), (ATTEMPT, "1".into()), (CALL, "1".into())].into();
    let bad = fx.gateway.call(&fx.replica, &|name| headers.get(name).cloned(), b"no json");
    assert_eq!(bad.0, 400);
    assert_eq!(hold(&fx.gateway.seen).sent, Vec::<Sent>::new());
}
