//! A model switch while the agent works (R17): the compaction runs on the old
//! model, the next call uses the new one, and the quiz still passes.

use daffy_core::log::payloads::CompactionReason;

use super::quiz::{BATCHES, HAIKU, Identity, Quiz, SONNET};

// spec/milestones.md M2 done-when 4.
#[test]
fn after_a_model_switch_mid_run_the_quiz_still_passes() {
    let mut q = Quiz::new("compaction_quiz_model_switch", Identity::Short);
    let switch_at = BATCHES - 2;
    for b in 0..switch_at {
        q.send_batch(b);
        q.m.settle();
    }
    q.send_batch(switch_at);
    let mut did = Vec::new();
    while did.last() != Some(&"call_model") {
        assert!(did.len() < 10, "no model step: {did:?}");
        did.push(q.tick());
    }
    // The operator changes the model while the agent works on the batch.
    q.edit_definition(&format!("model = \"{HAIKU}\""), &format!("model = \"{SONNET}\""));
    q.m.settle();
    for b in switch_at + 1..BATCHES {
        q.send_batch(b);
        q.m.settle();
    }
    let compactions = q.compactions();
    assert!(compactions.len() >= 3, "at least 3 compactions: {compactions:?}");
    let switched: Vec<_> =
        compactions.iter().filter(|c| c.1 == CompactionReason::ModelSwitch).collect();
    assert_eq!(switched.len(), 1, "{compactions:?}");
    assert_eq!(switched[0].2, HAIKU, "the fork runs on the old model");

    let (asked, right) = q.ask();
    assert!(compactions.iter().all(|c| c.0 < asked), "the quiz is after the last compaction");
    assert_eq!(q.compactions().len(), compactions.len(), "no compaction during the quiz");
    let models = q.models.lock().unwrap().clone();
    let first_new = models.iter().position(|m| m == SONNET).expect("a call on the new model");
    assert!(models[..first_new].iter().all(|m| m == HAIKU), "{models:?}");
    assert!(models[first_new..].iter().all(|m| m == SONNET), "the next call uses the new model");
    assert!(right.len() >= 18, "{} of 20 correct; missed {:?}", right.len(), Quiz::missed(&right));
    q.m.finish();
}
