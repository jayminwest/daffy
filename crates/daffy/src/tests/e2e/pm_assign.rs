//! The operator asks `daffy-pm` to track work: in that turn `state.md`
//! gains a `## Work` row, and a `send` to the operator names its id.

use daffy_core::log::EventKind;

use super::pm::{Pm, names, work_rows};

// spec/agents/pm.md "Tests"; spec/milestones.md M6 done-when 3.
#[test]
fn a_track_item_adds_a_work_row_and_a_send_to_the_operator_names_its_id_in_the_same_turn() {
    let mut pm = Pm::new("pm_assign");
    pm.m.send("track: write the M6 sign-off notes");
    pm.m.settle_within(100);
    let state = pm.state();
    let row = work_rows(&state)
        .into_iter()
        .find(|cells| cells.iter().any(|c| c.to_lowercase().contains("sign-off notes")))
        .unwrap_or_else(|| panic!("no ## Work row for the request:\n{state}"));
    let id = row[0].as_str();
    // Seed ids are the rule; the fixtures were recorded with w<n>
    // until daffy-2242b8 re-records them.
    let seed = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_hexdigit());
    let old = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    assert!(
        id.strip_prefix("daffy-").is_some_and(seed) || id.strip_prefix('w').is_some_and(old),
        "the row's id is not a seed id daffy-<hex>: {row:?}"
    );
    // One item, so everything after its delivery is its turn.
    let events = pm.m.events();
    let delivered: Vec<_> =
        events.iter().filter(|e| e.kind.name() == "inbox_delivered").map(|e| e.seq).collect();
    assert_eq!(delivered.len(), 1, "one item was delivered");
    assert!(
        events.iter().any(|e| matches!(e.kind, EventKind::StateChanged(_)) && e.seq > delivered[0]),
        "state.md changed in the turn"
    );
    let replies = pm.replies();
    assert!(
        replies.iter().any(|(seq, text)| *seq > delivered[0] && names(text, id)),
        "no send to the operator names {id}: {replies:?}"
    );
    pm.m.finish();
}
