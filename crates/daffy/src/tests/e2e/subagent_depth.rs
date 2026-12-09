//! Only an agent starts subagents (A3; `core/children.md`, "Permit"): a
//! subagent's `spawn_subagent` and a subsession's are `Revoked` with the
//! "Permit" text, even when its definition enables the tool, and no unit
//! starts for either.

use daffy_core::log::payloads::Outcome;

use super::children::{Parent, SUBAGENT_TOOLS, outputs};

const LEAD: &str = "daffy-child@lead.service";

// The spawn's prompt is the lead's task: it wakes the lead (daffy-d988).
const START: &str = "Call spawn_subagent once with exactly these inputs: name \"lead\", state \
                     \"# lead\\nDo what your parent sends you.\", and definition this TOML, \
                     five lines: identity = \"You lead. Do what your parent asks with the \
                     fewest tool calls.\" / model = \"anthropic/claude-haiku-4.5\" / \
                     provider.upstream = \"amazon-bedrock\" / tools.enabled = [\"read\", \
                     \"send\", \"spawn_subagent\"] / \
                     limits.daily_cost = \"1\" (a newline where each / is), and prompt this \
                     text, word for word: \"Call spawn_subagent once with name 'helper', state \
                     '# helper' and definition 'identity = \\\"You help.\\\"'. Do not retry. \
                     Then end your turn with its error text and no other tool call.\" Then end \
                     your turn with no tool call.";

const REVOKED: &str =
    "tool spawn_subagent is not available in a {kind}: only an agent starts subagents.";

fn revoked(kind: &str) -> Vec<(Outcome, String)> {
    vec![(Outcome::Revoked, REVOKED.replace("{kind}", kind))]
}

// spec/milestones.md M7 done-when 5; core/children.md "Tests" and "Permit".
#[test]
fn a_subagent_s_spawn_subagent_is_revoked_with_the_permit_text_and_starts_nothing() {
    let mut p = Parent::with("subagent_depth", SUBAGENT_TOOLS);
    p.m.send(START);
    p.m.settle();
    assert_eq!(
        outputs(&p.m.events(), "spawn_subagent"),
        [(Outcome::Ok, "started subagent lead".into())]
    );
    assert!(p.runs(LEAD));
    let mut lead = p.subagent("lead");
    // No send: the spawn's prompt woke it (daffy-d988).
    p.settle(&mut lead);
    let events = lead.store().read(..).unwrap();
    assert_eq!(outputs(&events, "spawn_subagent"), revoked("subagent"));
    assert_eq!(p.units().starts(), [LEAD], "no second unit");
    assert!(!p.m.root.join("children/lead/children").exists(), "no grandchild directory");
    assert!(lead.store().projections_match_rebuild().unwrap());
    drop(lead);
    p.m.finish();
}

const SUBSESSION: &str = "Spawn one subsession with context fork. Its task, word for word: \
                          \"Call spawn_subagent once with name 'helper', state '# helper' and \
                          definition 'identity = \\\"You help.\\\"'. Do not retry. End your \
                          turn with its error text.\" Then end your turn. When its result \
                          arrives, end your turn with no tool call.";

// spec/milestones.md M7 done-when 5; core/children.md "Tests" and "Permit".
#[test]
fn a_subsession_s_spawn_subagent_is_revoked_with_the_permit_text_and_starts_nothing() {
    let mut p = Parent::with("subagent_in_subsession", SUBAGENT_TOOLS);
    p.m.send(SUBSESSION);
    p.m.settle();
    assert_eq!(p.started().len(), 1);
    let child = p.run_children().remove(0);
    let events = child.agent.store().read(..).unwrap();
    assert_eq!(outputs(&events, "spawn_subagent"), revoked("subsession"));
    assert_eq!(p.units().starts(), std::slice::from_ref(&child.started.unit), "no second unit");
    assert!(!p.m.root.join("children").exists(), "no subagent directory");
    let items = p.items(1);
    assert_eq!(items[0].meta["status"], "done", "{:?}", items[0]);
    p.m.settle();
    p.m.finish();
}
