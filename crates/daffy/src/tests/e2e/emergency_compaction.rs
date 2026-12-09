//! A context that the provider rejects: the agent pauses, the operator runs
//! `daffy compact --emergency` and `daffy resume`, and the next request
//! succeeds without the rejected context (`core/compaction.md`, O20).

use std::sync::{Arc, Mutex};

use daffy_core::log::EventKind;
use daffy_core::log::payloads::{Outcome, StepKind};
use daffy_core::provider::{Faux, ProviderError};

use super::{Capture, Scenario, done};

// spec/milestones.md M2 done-when 7.
#[test]
fn after_a_rejected_context_an_emergency_compaction_lets_the_next_request_succeed() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    let rejected = Err(ProviderError::Rejected { status: 400, body: "prompt is too long".into() });
    let mut m = Scenario::build(super::TOOLS, "", move |_, _| {
        Arc::new(Capture { inner: Faux::new(vec![rejected, done()]), seen: s })
    });
    m.send("the oversized message");
    m.settle();
    let status = m.daffy(&["status", "--json"]);
    let status: serde_json::Value = serde_json::from_str(&status.out).unwrap();
    assert_eq!(status["activity"], "paused", "{status}");

    let r = m.daffy(&["compact", "--emergency", "the", "provider", "rejects", "the", "context"]);
    assert_eq!((r.code, r.out.as_str(), r.err.as_str()), (0, "", ""));
    let r = m.daffy(&["resume"]);
    assert_eq!(r.code, 0, "{}", r.err);
    m.send("again");
    m.settle();

    let reqs = seen.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2, "the rejected request and the next one");
    let next = serde_json::to_string(&reqs[1].messages).unwrap();
    assert!(!next.contains("oversized message"), "the rejected context is gone: {next}");
    assert!(next.contains("again"), "{next}");
    assert!(reqs[1].system.handoff().contains("emergency compaction by the operator"));
    let outcomes: Vec<Outcome> = m
        .events()
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::StepCompleted(c) if e.step_id.is_some() => Some((e.step_id, c.outcome)),
            _ => None,
        })
        .filter(|(id, _)| {
            m.events().iter().any(|e| {
                Some(e.seq) == *id
                    && matches!(&e.kind, EventKind::StepStarted(s) if s.kind == StepKind::Model)
            })
        })
        .map(|(_, o)| o)
        .collect();
    assert_eq!(outcomes.last(), Some(&Outcome::Ok), "{outcomes:?}");
    m.finish();
}
