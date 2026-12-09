//! A subagent definition outside the parent's subset (`core/children.md`,
//! "Subset"): agentd refuses the spawn with each field, the child's value
//! and the parent's, before it saves or starts anything. fleetd's check of
//! the same rules is `fleetd::tests::children`.

use daffy_core::log::payloads::Outcome;

use super::children::{Parent, SUBAGENT_TOOLS, outputs};

const ASK: &str = "Call spawn_subagent once with exactly these inputs: name \"lead\", state \
                   \"# lead\", and definition this TOML, five lines: identity = \"You \
                   lead.\" / model = \"openai/gpt-5\" / provider.upstream = \"openai\" / \
                   tools.enabled = [\"read\", \"codemode\"] / limits.daily_cost = \"50\" (a \
                   newline where each / is). It will fail: do not retry. Then end your turn \
                   with no tool call.";

// spec/milestones.md M7 done-when 5; core/children.md "Tests" and "Subset".
#[test]
fn a_subagent_beyond_the_parent_s_tools_model_and_budget_is_refused_with_the_fields() {
    let mut p = Parent::with("subagent_subset", SUBAGENT_TOOLS);
    p.m.send(ASK);
    p.m.settle();
    let events = p.m.events();
    let spawned = outputs(&events, "spawn_subagent");
    assert_eq!(spawned.len(), 1, "{spawned:?}");
    let (outcome, text) = &spawned[0];
    assert_eq!(*outcome, Outcome::Error, "{text}");
    let want = [
        "tools.enabled = [\"read\", \"codemode\"]: has codemode that the parent's does not. \
         Valid: a subset of [\"read\", \"write\", \"edit\", \"bash\", \"send\", \
         \"spawn_subsession\", \"spawn_subagent\", \"end_child\", \"list_children\"] (the \
         parent's).",
        "model = \"openai/gpt-5\": is not in the parent's children.models. Valid: one of \
         [\"anthropic/claude-haiku-4.5\"].",
        "limits.daily_cost = \"50.00\": is over the parent's. Valid: \"5.00\" (the parent's) \
         or less.",
        // Left out, children.models is the child's model: no second error.
    ];
    assert_eq!(text.lines().collect::<Vec<_>>(), want);
    assert_eq!(p.units().starts(), Vec::<String>::new(), "no unit starts");
    assert!(!p.m.root.join("children").exists(), "no child directory");
    assert!(!events.iter().any(|e| e.kind.name().starts_with("subagent_")), "no subagent_started");
    p.m.finish();
}
