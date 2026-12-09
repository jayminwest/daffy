//! A parent spawns 3 subsessions in one turn: they run at the same time,
//! the parent gets 3 result items in one envelope, and its log holds no
//! step of theirs.

use daffy_core::log::EventKind;
use daffy_core::log::payloads::{InboxItem, Outcome};

use super::children::{Child, Parent, outputs, steps};

const ASK: &str = "Spawn three subsessions in this one turn, all in parallel, each with context \
                   fork. Their tasks: compute 2+2, compute 3+3, compute 4+4; each replies with \
                   just the number and uses no tools. Then end your turn. When all three \
                   results arrive, reply with their sum as plain text, with no tool call.";

// spec/milestones.md M7 done-when 1; core/children.md "Tests".
#[test]
fn three_subsessions_of_one_turn_run_at_once_and_give_three_items_and_no_step_to_the_parent() {
    let mut p = Parent::new("subsession_parallel");
    p.m.send(ASK);
    let did = p.m.settle();
    assert_eq!(did, ["call_model", "run_tools", "call_model"], "one turn");
    let spawned = outputs(&p.m.events(), "spawn_subsession");
    assert_eq!(spawned.len(), 3, "{spawned:?}");
    assert!(spawned.iter().all(|(o, t)| *o == Outcome::Ok && t.starts_with("started subsession ")));
    let started = p.started();
    assert_eq!(started.len(), 3);
    assert!(started.iter().all(|s| p.runs(&s.unit)), "the three units run at once");

    let children = p.run_children();
    let items = p.items(3);
    for (c, item) in children.iter().zip(&items) {
        one_item_each(c, item);
    }

    assert_eq!(p.m.settle(), ["call_model"], "one envelope holds the three results");
    let envelope = p.m.envelopes().pop().unwrap();
    for c in &children {
        let source = format!("subsession:{}", c.started.step_id);
        assert!(envelope.contains(&source), "{envelope}");
    }
    let events = p.m.events();
    assert!(events.iter().all(|e| !matches!(e.kind, EventKind::SubsessionSeeded(_))));
    let mut own = steps(&events);
    own.sort();
    let want =
        ["model", "model", "model", "spawn_subsession", "spawn_subsession", "spawn_subsession"];
    assert_eq!(own, want, "the parent's log holds its own steps only");
    p.m.finish();
}

/// `item` is the result of `c`, whose steps are in its own log.
fn one_item_each(c: &Child, item: &InboxItem) {
    assert_eq!(item.dedupe_key, format!("subsession:{}", c.started.step_id));
    assert_eq!(item.meta["status"], "done", "{item:?}");
    assert!(!item.body.trim().is_empty(), "the body is its result: {item:?}");
    let own = steps(&c.agent.store().read(..).unwrap());
    assert!(own.contains(&"model".to_owned()), "its steps are in its own log: {own:?}");
}
