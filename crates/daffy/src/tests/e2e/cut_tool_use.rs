//! `core/provider.md`, "Tests": the recorded test that closes Q2. A
//! `tool_use` that `max_tokens` cuts, with thinking on, is removed; the
//! next request holds the changed message, and the provider accepts it.

use daffy_core::log::EventKind;
use daffy_core::log::payloads::{Outcome, StepOutput};
use daffy_core::provider::StopReason;

use super::Scenario;

// spec/core/provider.md "Tests"; the evidence for spec/decisions.md Q2.
#[test]
fn a_tool_use_cut_at_max_tokens_with_thinking_on_is_removed_and_the_next_request_is_accepted() {
    let extra = "max_tokens = 1400\nthinking = { type = \"enabled\", budget_tokens = 1024 }\n";
    let mut m = Scenario::new("cut_tool_use_thinking", extra);
    m.send(
        "Use the write tool to write a story of at least 1500 words about a lighthouse \
         keeper to story.txt. Think for one sentence at most, then call the tool.",
    );
    m.settle();
    // The `max_tokens` system item alone does not wake the agent: the
    // operator's next item does, and its request holds the changed message.
    m.send("Reply with the word ok. Do not call a tool.");
    m.settle();
    let models: Vec<_> = m
        .events()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::StepCompleted(c) => match c.output {
                StepOutput::Model(r) => Some((c.outcome, r)),
                StepOutput::Failed { error } => panic!("a model step failed: {error}"),
                StepOutput::Tool(_) => None,
            },
            _ => None,
        })
        .collect();
    assert!(models.len() >= 2, "two model steps");
    let (outcome, cut) = &models[0];
    assert_eq!(*outcome, Outcome::Ok);
    assert_eq!(cut.stop_reason, StopReason::MaxTokens, "{:?}", cut.content);
    let blocks = cut.content.as_array().unwrap();
    assert!(blocks.iter().any(|b| b["type"] == "thinking"), "thinking was on");
    assert!(blocks.iter().all(|b| b["type"] != "tool_use"), "the cut tool_use is removed");
    // The next request holds the changed message: the provider accepted it.
    assert_eq!(models[1].0, Outcome::Ok);
    let envelopes = m.envelopes();
    assert!(envelopes[1].contains("stopped at max_tokens"), "{}", envelopes[1]);
    m.finish();
}
