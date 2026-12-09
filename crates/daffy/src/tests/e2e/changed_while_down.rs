//! A file that the operator changes while agentd is down: the next start
//! logs it as an outside change.

use daffy_core::Hash;
use daffy_core::log::EventKind;
use daffy_core::log::payloads::{ChangeCause, FileHash};
use serde_json::json;

use super::{Scenario, call, done};

// spec/milestones.md M1 done-when 5.
#[test]
fn a_file_changed_while_agentd_was_down_is_file_changed_external_with_the_old_and_new_hash() {
    let mut m = Scenario::scripted("", vec![call("read", &json!({"path": "a.txt"})), done()]);
    let file = m.home().join("a.txt");
    std::fs::write(&file, "before\n").unwrap();
    m.send("read a.txt");
    m.settle();
    m.kill();
    std::fs::write(&file, "after, by the operator\n").unwrap();
    m.restart(Vec::new());
    let events = m.events();
    let changes: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::FileChanged(c) => Some((e.seq, c)),
            _ => None,
        })
        .collect();
    assert_eq!(changes.len(), 1, "{changes:?}");
    let (seq, c) = changes[0];
    assert_eq!(c.path, file);
    assert_eq!(c.cause, ChangeCause::External);
    assert_eq!(c.old_hash, Some(FileHash::Content(Hash::of(b"before\n"))));
    assert_eq!(c.new_hash, Some(FileHash::Content(Hash::of(b"after, by the operator\n"))));
    // Startup step 10 (the files check) comes before `agentd_started`.
    let started = events.iter().rev().find(|e| e.kind.name() == "agentd_started").unwrap().seq;
    assert!(seq < started);
    m.finish();
}
