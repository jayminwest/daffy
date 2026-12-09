use daffy_core::codemode::gateway::Answer;
use daffy_core::codemode::{CallOutcome, args_hash};
use daffy_core::log::payloads::{
    EffectPolicy, GatewayCallCompleted, GatewayCallStarted, Outcome, OutputBody, StepCompleted,
    StepKind, StepOutput, StepStarted, ToolCall, ToolOutput,
};
use daffy_core::log::{Event, EventKind, Source};
use daffy_core::{Seq, Timestamp};
use serde_json::json;

use super::check;
use crate::fleet::hold;
use crate::gateway::{Arrival, Gateway, Sent};
use crate::script::SCRIPTS;

/// The step of the tests: its `step_started` is event 10.
const STEP: Seq = Seq(10);

fn event(seq: u64, kind: EventKind) -> Event {
    Event { seq: Seq(seq), ts: Timestamp(0), kind, source: Source::agentd(), step_id: Some(STEP) }
}

fn started(seq: u64, attempt: u32) -> Event {
    let call = ToolCall { model_step: Seq(9), tool_use_id: SCRIPTS[0].id.into() };
    event(
        seq,
        EventKind::StepStarted(StepStarted {
            kind: StepKind::Tool { name: "codemode".into(), call },
            input: json!({"script": SCRIPTS[0].script}),
            policy: EffectPolicy::Rerun,
            attempt,
        }),
    )
}

fn call(seq: u64, n: u32) -> Event {
    let args = json!({"a": n, "b": n});
    event(
        seq,
        EventKind::GatewayCallStarted(GatewayCallStarted {
            step_id: STEP,
            attempt: 1,
            n,
            tool: "kill.add".into(),
            args_hash: args_hash(&args),
            args,
            runtime: "test".into(),
        }),
    )
}

fn answered(seq: u64, n: u32) -> Event {
    event(
        seq,
        EventKind::GatewayCallCompleted(GatewayCallCompleted {
            step_id: STEP,
            n,
            outcome: CallOutcome::Ok,
            result: json!(2 * n),
            duration_ms: 0,
        }),
    )
}

/// Call `n` closed with no answer.
fn unknown(seq: u64, n: u32) -> Event {
    let mut e = answered(seq, n);
    if let EventKind::GatewayCallCompleted(c) = &mut e.kind {
        c.outcome = CallOutcome::Unknown;
        c.result = json!("interrupted");
    }
    e
}

fn completed(seq: u64, outcome: Outcome, text: &str) -> Event {
    let out = ToolOutput {
        body: OutputBody::Text { text: text.into() },
        is_error: outcome != Outcome::Ok,
        view: None,
        blocked_by: None,
    };
    event(
        seq,
        EventKind::StepCompleted(StepCompleted {
            outcome,
            output: StepOutput::Tool(out),
            duration_ms: 0,
            verified: false,
        }),
    )
}

/// A step that ran calls 1-3 and completed `outcome` with `text`.
fn log(outcome: Outcome, text: &str) -> Vec<Event> {
    vec![
        started(10, 1),
        call(11, 1),
        answered(12, 1),
        call(13, 2),
        answered(14, 2),
        call(15, 3),
        answered(16, 3),
        completed(17, outcome, text),
    ]
}

fn errors(events: &[Event], gateway: Option<&Gateway>) -> (Vec<String>, u32) {
    let mut errors = Vec::new();
    let scripts = check(events, gateway, &mut errors);
    (errors, scripts)
}

fn gateway() -> (tempfile::TempDir, std::sync::Arc<Gateway>) {
    let dir = tempfile::tempdir().unwrap();
    let g = Gateway::start(dir.path()).unwrap();
    (dir, g)
}

#[test]
fn a_script_with_its_calls_closed_and_the_output_of_a_run_with_no_kill_passes() {
    let (_dir, g) = gateway();
    let (e, scripts) = errors(&log(Outcome::Ok, SCRIPTS[0].output), Some(&g));
    assert_eq!(e, Vec::<String>::new());
    assert_eq!(scripts, 1);
    let (e, scripts) = errors(&log(Outcome::Ok, "anything"), None);
    assert_eq!((e, scripts), (Vec::<String>::new(), 0));
}

#[test]
fn another_output_or_outcome_with_a_gateway_fails_invariant_4() {
    let (_dir, g) = gateway();
    let (e, _) = errors(&log(Outcome::Ok, "one 4"), Some(&g));
    assert!(e.iter().any(|e| e.contains("codemode invariant 4")), "{e:?}");
    let (e, _) = errors(&log(Outcome::Error, "diverged"), Some(&g));
    assert!(e.iter().any(|e| e.contains("ended Error")), "{e:?}");
    let (e, scripts) = errors(&log(Outcome::Poisoned, "poisoned"), Some(&g));
    assert_eq!((e, scripts), (Vec::<String>::new(), 0));
}

/// The fork's refusal of `codemode` (`core/compaction.md`, "Fork tools").
const REVOKED: &str =
    "tool codemode is not available during compaction. Use: read, write, edit, search.";

/// `events` as steps of the fork of the compaction that event 5 started.
fn in_fork(mut events: Vec<Event>) -> Vec<Event> {
    for e in &mut events {
        e.source = daffy_core::compaction::fork_source(Seq(5));
    }
    events
}

#[test]
fn a_fork_step_passes_invariant_4_only_revoked_or_poisoned_with_no_call() {
    let (_dir, g) = gateway();
    let revoked = vec![started(10, 1), completed(11, Outcome::Revoked, REVOKED)];
    for gateway in [Some(&*g), None] {
        assert_eq!(errors(&in_fork(revoked.clone()), gateway), (Vec::<String>::new(), 0));
    }
    let poisoned = vec![started(10, 1), completed(11, Outcome::Poisoned, "poisoned")];
    assert_eq!(errors(&in_fork(poisoned), Some(&g)), (Vec::<String>::new(), 0));
    // Outside a fork, `Revoked` is not what a run with no kill gives.
    let (e, _) = errors(&revoked, Some(&g));
    assert!(e.iter().any(|e| e.contains("ended Revoked")), "{e:?}");
    // In a fork, a step that ran its calls broke the permit, whatever its
    // outcome or output.
    for (outcome, text) in [(Outcome::Ok, SCRIPTS[0].output), (Outcome::Revoked, REVOKED)] {
        let (e, scripts) = errors(&in_fork(log(outcome, text)), Some(&g));
        assert!(
            e.iter().any(|e| e.contains("codemode invariant 4")
                && e.contains(&format!("compaction fork and ended {outcome:?} after 3 calls"))),
            "{e:?}"
        );
        assert_eq!(scripts, 0);
    }
    let ok = vec![started(10, 1), completed(11, Outcome::Ok, SCRIPTS[0].output)];
    let (e, _) = errors(&in_fork(ok), None);
    assert!(e.iter().any(|e| e.contains("fork and ended Ok after 0 calls")), "{e:?}");
}

#[test]
fn a_logged_result_other_than_the_gateway_answer_fails_invariant_4() {
    let (_dir, g) = gateway();
    hold(&g.seen).answers.insert((STEP, 2), Answer::ok(json!(5)));
    let (e, _) = errors(&log(Outcome::Ok, SCRIPTS[0].output), Some(&g));
    assert!(e.iter().any(|e| e.contains("call 2") && e.contains("answered ok 5")), "{e:?}");
    // `recover()` closed call 2 of a poisoned step `unknown`: its answer
    // never reached the script.
    let mut events = log(Outcome::Poisoned, "poisoned");
    events[4] = unknown(14, 2);
    hold(&g.seen).answers.insert((STEP, 2), Answer::ok(json!(4)));
    assert_eq!(errors(&events, Some(&g)).0, Vec::<String>::new());
    let last = events.len() - 1;
    events[last] = completed(17, Outcome::Ok, SCRIPTS[0].output);
    let (e, _) = errors(&events, Some(&g));
    assert!(e.iter().any(|e| e.contains("logged unknown") && e.contains("answered ok 4")), "{e:?}");
}

#[test]
fn a_call_started_twice_or_completed_unstarted_fails_invariant_2() {
    let mut events = log(Outcome::Ok, "x");
    events.insert(2, call(12, 1));
    events.push(answered(18, 4));
    let (e, _) = errors(&events, None);
    assert!(e.iter().any(|e| e.contains("two gateway_call_started")), "{e:?}");
    assert!(e.iter().any(|e| e.contains("call 4 with no earlier")), "{e:?}");
    let mut stray = answered(1, 1);
    stray.step_id = Some(Seq(1));
    let (e, _) = errors(&[stray], None);
    assert!(e.iter().any(|e| e.contains("not a codemode step")), "{e:?}");
}

#[test]
fn a_completed_step_with_an_open_call_fails_invariant_5_poisoned_too() {
    let mut events = log(Outcome::Ok, "x");
    events.remove(6);
    let (e, _) = errors(&events, None);
    assert!(e.iter().any(|e| e.contains("codemode invariant 5")), "{e:?}");
    let last = events.len() - 1;
    events[last] = completed(17, Outcome::Poisoned, "poisoned");
    let (e, _) = errors(&events, None);
    assert!(e.iter().any(|e| e.contains("completed Poisoned with 1 calls open")), "{e:?}");
}

#[test]
fn a_call_sent_by_an_attempt_after_its_completion_fails_invariant_3() {
    let (_dir, g) = gateway();
    let mut events = log(Outcome::Ok, SCRIPTS[0].output);
    let end = events.pop().unwrap();
    events.push(started(18, 2));
    events.push(Event { seq: Seq(19), ..end });
    hold(&g.seen).arrivals.extend([
        Arrival { step_id: STEP, attempt: 1, n: 1 },
        Arrival { step_id: STEP, attempt: 2, n: 3 },
    ]);
    let (e, _) = errors(&events, Some(&g));
    assert!(e.iter().any(|e| e.contains("codemode invariant 3") && e.contains("call 3")), "{e:?}");
    assert_eq!(e.len(), 1, "{e:?}");
}

#[test]
fn a_key_or_a_call_twice_at_the_backend_fails() {
    let (_dir, g) = gateway();
    let sent = |key: &str, n| Sent {
        key: key.into(),
        step_id: STEP,
        n,
        tool: "kill.add".into(),
        args_hash: args_hash(&json!({"a": 1, "b": 1})),
    };
    hold(&g.seen).sent.extend([sent("kill/1/10/1", 1), sent("kill/1/10/1", 1)]);
    let (e, _) = errors(&log(Outcome::Ok, SCRIPTS[0].output), Some(&g));
    assert!(e.iter().any(|e| e.contains("key kill/1/10/1 reached the backend twice")), "{e:?}");
    hold(&g.seen).sent = vec![sent("kill/1/10/1", 1), sent("kill/1/10/2", 2)];
    let (e, _) = errors(&log(Outcome::Ok, SCRIPTS[0].output), Some(&g));
    assert!(e.iter().any(|e| e.contains("to the backend twice (the second as call 2)")), "{e:?}");
}
