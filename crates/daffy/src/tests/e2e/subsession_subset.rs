//! A spawn outside the parent's subset (`core/children.md`, "Tools",
//! "Subset"): a tool the parent does not have, a model with `fork`, and a
//! `fresh` model that is not in `children.models` each fail with the field,
//! the child's value and the parent's; no unit starts.

use daffy_core::log::payloads::Outcome;

use super::children::{Parent, outputs};

const ASK: &str = "Call spawn_subsession three times in this one turn, in parallel, with \
                   exactly these inputs: {\"task\": \"a\", \"context\": \"fork\", \"tools\": \
                   [\"read\", \"codemode\"]}; {\"task\": \"b\", \"context\": \"fork\", \"model\": \
                   \"anthropic/claude-sonnet-4.5\"}; {\"task\": \"c\", \"context\": \"fresh\", \
                   \"model\": \"openai/gpt-5\"}. Each will fail: do not retry. Then end your turn \
                   with no tool call.";

// spec/milestones.md M7 done-when 5; core/children.md "Failures".
#[test]
fn a_spawn_beyond_the_parent_s_tools_or_models_fails_with_the_values_and_starts_no_unit() {
    let mut p = Parent::new("subsession_subset");
    p.m.send(ASK);
    p.m.settle();
    let mut got: Vec<String> = outputs(&p.m.events(), "spawn_subsession")
        .into_iter()
        .map(|(outcome, text)| {
            assert_eq!(outcome, Outcome::Error, "{text}");
            text
        })
        .collect();
    got.sort();
    let want = [
        "a forked subsession uses your model anthropic/claude-haiku-4.5: its cache and thinking \
         blocks belong to it. Leave model out, or use context fresh.",
        "model openai/gpt-5 is not in your children.models. Use one of: \
         anthropic/claude-haiku-4.5.",
        "tools codemode are not in your tools.enabled. Pick from: read, write, edit, bash, \
         send, set_timer, list_timers, cancel_timer, spawn_subsession, end_child, \
         list_children.",
    ];
    assert_eq!(got, want);
    assert_eq!(p.started().len(), 0, "no subsession_started");
    assert_eq!(p.units().starts(), Vec::<String>::new(), "no unit starts");
    p.m.finish();
}
