//! A kill and restart after a threshold compaction: the context that agentd
//! rebuilds from the log is byte-identical to the one it sent before the
//! kill (`core/context.md`, invariant 1).

use std::sync::{Arc, Mutex};

use daffy_core::Hash;
use daffy_core::log::EventKind;
use daffy_core::log::payloads::{ModelInput, StepKind};
use daffy_core::provider::{Faux, ProviderError, Response, StopReason, Usage, serialize};
use serde_json::json;

use super::{Capture, Scenario, call, done};

/// A tool call whose usage puts the context over `compact_at`.
fn over_threshold() -> Result<Response, ProviderError> {
    let mut r = call("read", &json!({"path": "f.txt"}));
    if let Ok(r) = r.as_mut() {
        r.usage = Usage { input_tokens: 5_000, ..Usage::default() };
    }
    r
}

/// The final message of the compaction's fork.
fn handoff() -> Result<Response, ProviderError> {
    let mut r = done();
    if let Ok(r) = r.as_mut() {
        r.content = json!([{"type": "text", "text": "<handoff>answer the operator</handoff>"}]);
        r.stop_reason = StopReason::EndTurn;
    }
    r
}

// spec/milestones.md M2 done-when 3.
#[test]
fn a_model_step_killed_after_a_compaction_rebuilds_a_byte_identical_request() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let cfg = Arc::new(Mutex::new(None));
    let (s, c) = (seen.clone(), cfg.clone());
    let script = vec![over_threshold(), handoff(), done()];
    let mut m = Scenario::build(
        super::TOOLS,
        "compaction.compact_at = 3600\ncompaction.keep_tokens = 500\n",
        move |def, _| {
            *c.lock().unwrap() = Some(def.provider);
            Arc::new(Capture { inner: Faux::new(script), seen: s })
        },
    );
    std::fs::write(m.home().join("f.txt"), "facts\n").unwrap();
    m.send("read f.txt");
    let completed = |m: &Scenario| {
        m.events().iter().filter(|e| e.kind.name() == "compaction_completed").count()
    };
    for _ in 0..20 {
        if completed(&m) == 2 {
            break;
        }
        let agent = m.agent.as_mut().unwrap();
        m.rt.block_on(agent.tick()).unwrap();
    }
    assert_eq!(completed(&m), 2, "init and a threshold compaction");

    // The kill: the next model step's `step_completed` cannot commit.
    m.agent()
        .store()
        .db()
        .execute_batch(
            "CREATE TRIGGER kill BEFORE INSERT ON events
             WHEN NEW.kind = 'step_completed'
             BEGIN SELECT RAISE(ABORT, 'killed'); END;",
        )
        .unwrap();
    m.send("what is in f.txt?");
    let agent = m.agent.as_mut().unwrap();
    let died = (0..20).any(|_| m.rt.block_on(agent.tick()).is_err());
    assert!(died, "the model step did not reach its commit");
    m.agent().store().db().execute_batch("DROP TRIGGER kill").unwrap();
    m.kill();
    let before = seen.lock().unwrap().last().cloned().expect("a request before the kill");

    let again = Arc::new(Mutex::new(Vec::new()));
    let restarted = Capture { inner: Faux::new(vec![done()]), seen: again.clone() };
    m.start(&(Arc::new(restarted) as Arc<dyn daffy_core::provider::Provider>));
    m.settle();
    let after = again.lock().unwrap().first().cloned().expect("the step ran again");

    assert!(before.system.handoff().ends_with("answer the operator"), "after the compaction");
    let cfg = cfg.lock().unwrap().clone().unwrap();
    let (before, after) = (serialize(&before, &cfg), serialize(&after, &cfg));
    assert_eq!(after, before, "the rebuilt request differs from the one before the kill");
    let events = m.events();
    let stored = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::StepStarted(s)
                if s.kind == StepKind::Model && e.source.as_str() == "agentd" =>
            {
                serde_json::from_value::<ModelInput>(s.input.clone()).ok()
            }
            _ => None,
        })
        .next_back()
        .unwrap();
    assert_eq!(stored.request_hash, Hash::of(&after));
    m.finish();
}
