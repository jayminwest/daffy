//! A forked subsession's first request is the parent's last request, byte
//! for byte, then the role block: the warm cache serves its prefix (R8).

use daffy_core::children::{ChildContext, Spawn, role_block};
use daffy_core::log::EventKind;
use daffy_core::provider::{Role, serialize};

use super::children::Parent;

const ASK: &str = "Spawn one subsession with context fork. Its task: reply with the word ready, \
                   using no tools. Then end your turn. When its result arrives, end your turn \
                   with no tool call.";

// spec/milestones.md M7 done-when 2; core/children.md "Tests".
#[test]
fn a_forked_subsession_s_first_request_is_the_parent_s_last_request_then_the_role_block() {
    let mut p = Parent::new("subsession_fork");
    p.m.send(ASK);
    p.m.settle();
    let parent = p.seen.get();
    assert_eq!(parent.len(), 2, "the spawn's model step, then the end of the turn");
    let mut children = p.run_children();
    assert_eq!(children.len(), 1);
    let child = children.remove(0);
    let mut first = child.seen.get().remove(0);
    let role = first.messages.pop().unwrap();

    let cfg = &p.def.provider;
    assert_eq!(
        String::from_utf8(serialize(&first, cfg)).unwrap(),
        String::from_utf8(serialize(&parent[0], cfg)).unwrap(),
        "before the role block, the bytes of the request that called the spawn"
    );
    let seeded = child.agent.store().read(..).unwrap().into_iter().find_map(|e| match e.kind {
        EventKind::SubsessionSeeded(s) => Some(s),
        _ => None,
    });
    let seeded = seeded.unwrap();
    let spawn = Spawn {
        parent: "e2e",
        step_id: child.started.step_id,
        task: &seeded.task,
        context: ChildContext::Fork,
        model: &child.started.model.0,
        reasoning: None,
    };
    assert_eq!(role.role, Role::User);
    assert_eq!(role.content[0]["text"], role_block(&spawn, p.def.children.result_max));

    let items = p.items(1);
    assert_eq!(items[0].meta["status"], "done", "{:?}", items[0]);
    p.m.settle();
    p.m.finish();
}
