//! A subsession starts nothing (A3): its `spawn_subsession` and its `send`
//! are `Revoked` with the "Permit" text, no second unit starts, and it still
//! ends with its result.

use daffy_core::log::payloads::Outcome;

use super::children::{Parent, outputs};

const ASK: &str = "Spawn one subsession with context fork. Its task, word for word: \"Call \
                   spawn_subsession once with task 'count to 3' and context fresh. Then call \
                   send once with to 'operator' and text 'hi'. Do not retry either call. End \
                   your turn with the error text of each.\" Then end your turn. When its \
                   result arrives, end your turn with no tool call.";

// spec/milestones.md M7 done-when 5; core/children.md "Tests" and "Permit".
#[test]
fn a_subsession_s_spawn_and_send_are_revoked_with_the_permit_text_and_start_nothing() {
    let mut p = Parent::new("subsession_depth");
    p.m.send(ASK);
    p.m.settle();
    assert_eq!(p.started().len(), 1);
    let mut children = p.run_children();
    let child = children.remove(0);
    let events = child.agent.store().read(..).unwrap();
    let spawned = outputs(&events, "spawn_subsession");
    assert_eq!(
        spawned,
        [(
            Outcome::Revoked,
            "tool spawn_subsession is not available in a subsession: a subsession starts \
             nothing."
                .to_owned()
        )]
    );
    let sent = outputs(&events, "send");
    assert_eq!(
        sent,
        [(
            Outcome::Revoked,
            "a subsession reports through its result. End your turn with the result.".to_owned()
        )]
    );
    assert_eq!(p.units().starts(), std::slice::from_ref(&child.started.unit), "no second unit");
    let items = p.items(1);
    assert_eq!(items[0].meta["status"], "done", "{:?}", items[0]);
    p.m.settle();
    p.m.finish();
}
