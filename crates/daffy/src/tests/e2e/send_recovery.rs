//! A `send` to `cli` that a kill left in flight: the next start verifies it
//! inside `recover()` and does not send it again.

use daffy_core::log::EventKind;
use daffy_core::log::payloads::{Outcome, StepKind};
use serde_json::json;

use super::{Scenario, call, done};

// spec/core/step.md "Tests": a `Verify` step whose effect happened, killed
// before `step_completed`, is `Ok, verified: true` and ran once.
// spec/milestones.md M1 done-when 1.
#[test]
fn a_send_to_cli_killed_before_its_commit_is_ok_verified_after_restart_with_one_reply() {
    let mut m = Scenario::scripted("", vec![call("send", &json!({"to": "cli", "text": "pong"}))]);
    // The kill: the send step's `step_completed` cannot commit.
    m.agent()
        .store()
        .db()
        .execute_batch(
            "CREATE TRIGGER kill BEFORE INSERT ON events
             WHEN NEW.kind = 'step_completed' AND NEW.payload LIKE '%sent to%'
             BEGIN SELECT RAISE(ABORT, 'killed'); END;",
        )
        .unwrap();
    m.send("reply pong");
    let agent = m.agent.as_mut().unwrap();
    let died = (0..20).any(|_| m.rt.block_on(agent.tick()).is_err());
    assert!(died, "the send step did not reach its commit");
    m.agent().store().db().execute_batch("DROP TRIGGER kill").unwrap();
    m.kill();
    // After `recover`, the model sees the verified result and ends its turn.
    m.restart(vec![done()]);
    m.settle();
    let events = m.events();
    let send = events
        .iter()
        .find(|e| matches!(&e.kind, EventKind::StepStarted(s) if matches!(&s.kind, StepKind::Tool { name, .. } if name == "send")))
        .unwrap()
        .seq;
    let started = events
        .iter()
        .filter(|e| e.step_id == Some(send) && e.kind.name() == "step_started")
        .count();
    let completed: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::StepCompleted(c) if e.step_id == Some(send) => Some(c),
            _ => None,
        })
        .collect();
    assert_eq!(started, 1, "the send ran once");
    assert_eq!(completed.len(), 1);
    assert_eq!((completed[0].outcome, completed[0].verified), (Outcome::Ok, true));
    let r = m.daffy(&["chat", "--since", "0"]);
    assert_eq!(r.code, 0, "{}", r.err);
    let replies = r.out.lines().filter(|l| l.contains(" e2e: ")).collect::<Vec<_>>();
    assert_eq!(replies.len(), 1, "{}", r.out);
    assert!(replies[0].contains("pong"), "{}", r.out);
    m.finish();
}
