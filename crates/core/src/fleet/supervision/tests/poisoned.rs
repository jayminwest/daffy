//! Clear a poisoned step, and a compact refused while the agent is paused
//! (`fleetd/dashboard.md`, "Poisoned steps" and "Actions"), on a real
//! replica.

use serde_json::json;

use super::{Fx, events, fx, name, raise_in, replicate};
use crate::Seq;
use crate::fleet::supervision::{
    Cleared, OperatorOp, SupError, acks, clear_poisoned, command, hold, kill, pending,
    poisoned::{self, poisoned},
    unkill,
};
use crate::fleet::{Actor, AgentName};
use crate::log::payloads::{
    AgentPaused, AgentResumed, AlertCode, EffectPolicy, Outcome, PauseBy, StepCompleted, StepKind,
    StepOutput, StepPoisoned, StepStarted, ToolCall,
};
use crate::log::{EventKind, NewEvent, StepLink, Store};

fn dash() -> Actor {
    Actor::Dashboard("op@x.y".into())
}

fn log(f: &Fx) -> Store {
    Store::create(&f.dir.path().join("agent.db"), "pm", f.clock.clone()).unwrap()
}

/// A step that crashed agentd 3 times, as `core/step` poisons it: a model
/// step also pauses the agent by `Agentd`. Returns its id.
fn poison(log: &mut Store, model: bool) -> Seq {
    let kind = if model {
        StepKind::Model
    } else {
        let call = ToolCall { model_step: Seq(1), tool_use_id: "toolu_1".into() };
        StepKind::Tool { name: "bash".into(), call }
    };
    let started = StepStarted { kind, input: json!({}), policy: EffectPolicy::Rerun, attempt: 3 };
    let id = log.append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This));
    let id = id.unwrap();
    let of = |kind| NewEvent::new(kind).step(StepLink::Of(id));
    let last_error = (!model).then(|| "killed".to_owned());
    let p = StepPoisoned { attempts: 3, last_error };
    log.append(of(EventKind::StepPoisoned(p))).unwrap();
    let output = StepOutput::Failed { error: "crashed".into() };
    let done =
        StepCompleted { outcome: Outcome::Poisoned, output, duration_ms: 0, verified: false };
    log.append(of(EventKind::StepCompleted(done))).unwrap();
    if model {
        let reason = format!("model step {id}: not run: this call crashed agentd 3 times");
        let paused = AgentPaused { by: PauseBy::Agentd, reason };
        log.append(NewEvent::new(EventKind::AgentPaused(paused))).unwrap();
    }
    raise_in(log, AlertCode::Poisoned, &format!("step {id} crashed agentd 3 times."));
    id
}

fn operator_ops(f: &Fx) -> Vec<(String, String)> {
    let cmds = pending(f.db.db(), "pm", 0).unwrap().into_iter();
    cmds.filter(|c| c.by == "operator").map(|c| (c.op, c.reason)).collect()
}

fn count(f: &Fx, kind: &str) -> usize {
    events(&f.db).iter().filter(|e| e.kind == kind).count()
}

#[test]
fn a_compact_is_refused_while_the_replica_says_paused() {
    let mut f = fx(&["pm"]);
    let pm: AgentName = name("pm");
    let mut log = log(&f);
    let paused = AgentPaused { by: PauseBy::Operator, reason: "operator: wait".into() };
    log.append(NewEvent::new(EventKind::AgentPaused(paused))).unwrap();
    let path = replicate(&f, &log);
    let compact = |f: &mut Fx| command(&mut f.db, &path, &pm, OperatorOp::Compact, &dash(), "");
    let e = compact(&mut f).unwrap_err();
    assert!(matches!(e, SupError::Paused { .. }), "{e}");
    assert_eq!((e.to_string().as_str(), e.code()), ("pm is paused", "conflict"));
    assert!(operator_ops(&f).is_empty(), "a refused compact queues nothing");
    // A pause is no refusal: the operator may send it twice.
    command(&mut f.db, &path, &pm, OperatorOp::Pause, &dash(), "").unwrap();
    log.append(NewEvent::new(EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator })))
        .unwrap();
    replicate(&f, &log);
    compact(&mut f).unwrap();
    let ops: Vec<String> = operator_ops(&f).into_iter().map(|o| o.0).collect();
    assert_eq!(ops, ["pause", "compact"]);
}

#[test]
fn a_clear_of_a_poisoned_model_step_resumes_and_acks_its_alert() {
    let mut f = fx(&["pm"]);
    let pm = name("pm");
    let mut log = log(&f);
    let other = poison(&mut log, false);
    let step = poison(&mut log, true);
    let path = replicate(&f, &log);
    assert_eq!(poisoned(&path).unwrap(), [other, step]);
    let clear = |f: &mut Fx, s| clear_poisoned(&mut f.db, &path, &pm, s, &dash());

    let e = clear(&mut f, Seq(999)).unwrap_err();
    assert_eq!(
        e.to_string(),
        format!("step 999 of pm is not poisoned. Poisoned steps: {other}, {step}.")
    );
    assert_eq!(e.code(), "not_found");
    assert_eq!(count(&f, "alert"), 0, "a refusal before the checks copies nothing");

    // Under the kill switch the resume may not run: nothing is acked either.
    kill(&mut f.db, &Actor::Operator, "runaway").unwrap();
    let e = clear(&mut f, step).unwrap_err();
    assert!(matches!(e, SupError::KillSwitch), "{e}");
    assert_eq!((count(&f, "alert_acked"), operator_ops(&f).len()), (0, 0));
    unkill(&mut f.db, &Actor::Operator, "ok").unwrap();

    let open = acks::open(f.db.db(), Some("pm")).unwrap();
    let alert = open.iter().find(|o| o.alert.text.starts_with(&format!("step {step} "))).unwrap();
    // Each step with its alert's replica seq: the box the dashboard clears it from.
    let steps = poisoned::alerts(&path).unwrap();
    assert_eq!(steps.iter().map(|p| p.step).collect::<Vec<_>>(), [other, step]);
    assert_eq!(alert.alert.seq, Some(steps[1].alert));
    let cleared = clear(&mut f, step).unwrap();
    let resume = Some(pending(f.db.db(), "pm", 0).unwrap().last().unwrap().id);
    assert_eq!(cleared, Cleared { resumed: resume, acked: vec![alert.seq] });
    assert_eq!(
        operator_ops(&f),
        [("resume".into(), format!("dashboard:op@x.y: cleared poisoned step {step}"))]
    );
    let open = acks::open(f.db.db(), Some("pm")).unwrap();
    assert_eq!(open.len(), 1, "the other step's alert stays open");
    let ack = &acks::acks(f.db.db(), Seq(0)).unwrap()[&alert.seq];
    assert_eq!(
        (ack.by.as_str(), ack.note.clone()),
        ("dashboard:op@x.y", format!("cleared poisoned step {step}"))
    );
}

#[test]
fn each_poisoned_steps_alert_carries_its_tool_attempts_and_last_error() {
    let f = fx(&["pm"]);
    let mut log = log(&f);
    let (tool, model) = (poison(&mut log, false), poison(&mut log, true));
    let path = replicate(&f, &log);
    let shown: Vec<_> = poisoned::alerts(&path)
        .unwrap()
        .into_iter()
        .map(|p| (p.step, p.tool, p.attempts, p.last_error))
        .collect();
    assert_eq!(
        shown,
        [(tool, "bash".into(), 3, Some("killed".into())), (model, "model".into(), 3, None)]
    );
}

#[test]
fn a_clear_of_a_poisoned_tool_step_only_acks_and_a_hold_refuses_the_model_steps_resume() {
    let mut f = fx(&["pm"]);
    let pm = name("pm");
    let mut log = log(&f);
    let tool = poison(&mut log, false);
    let model = poison(&mut log, true);
    let path = replicate(&f, &log);
    let clear = |f: &mut Fx, s| clear_poisoned(&mut f.db, &path, &pm, s, &dash());
    hold(&mut f.db, &pm, &Actor::Operator, "debugging").unwrap();
    // The last pause names the model step, not the tool step: no resume,
    // so the hold refuses nothing.
    let cleared = clear(&mut f, tool).unwrap();
    assert_eq!((cleared.resumed, cleared.acked.len()), (None, 1));
    assert_eq!(clear(&mut f, tool).unwrap().acked, [], "acked once");
    let e = clear(&mut f, model).unwrap_err();
    assert!(matches!(e, SupError::Held { .. }), "{e}");
    assert_eq!(operator_ops(&f), Vec::<(String, String)>::new(), "no resume");
    let none = clear_poisoned(&mut f.db, &path, &name("zz"), tool, &dash()).unwrap_err();
    assert_eq!(none.code(), "not_found");
}
