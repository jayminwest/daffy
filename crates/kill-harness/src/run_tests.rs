use std::path::Path;

use super::forget_poisoned;
use crate::{POISONED, STATE};

/// An `agent.db` with model steps 9 and 20 (20 poisoned) and tool step 12
/// (poisoned).
fn log(root: &Path) {
    let db = rusqlite::Connection::open(root.join(agentd::startup::DB)).unwrap();
    db.execute_batch(
        "CREATE TABLE events (seq INTEGER PRIMARY KEY, kind TEXT, step_id INTEGER, payload TEXT);
         INSERT INTO events VALUES
           (9, 'step_started', 9, '{\"kind\":{\"type\":\"model\"}}'),
           (12, 'step_started', 12, '{\"kind\":{\"type\":\"tool\"}}'),
           (13, 'step_poisoned', 12, '{}'),
           (20, 'step_started', 20, '{\"kind\":{\"type\":\"model\"}}'),
           (21, 'step_poisoned', 20, '{}');",
    )
    .unwrap();
}

fn read(root: &Path, name: &str) -> String {
    std::fs::read_to_string(root.join(name)).unwrap_or_default()
}

#[test]
fn a_poisoned_model_step_leaves_the_step_order_and_its_calls_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    log(dir.path());
    let calls = "{\"index\":0,\"step_id\":9}\n{\"index\":1,\"step_id\":20}\n\
                 {\"index\":1,\"step_id\":20}\n";
    std::fs::write(dir.path().join(STATE), calls).unwrap();
    forget_poisoned(dir.path()).unwrap();
    assert_eq!(read(dir.path(), STATE), "{\"index\":0,\"step_id\":9}\n");
    let gone = "{\"index\":1,\"step_id\":20}\n{\"index\":1,\"step_id\":20}\n";
    assert_eq!(read(dir.path(), POISONED), gone);
    // Again, and with no state file: nothing changes.
    forget_poisoned(dir.path()).unwrap();
    assert_eq!(read(dir.path(), POISONED), gone);
    std::fs::remove_file(dir.path().join(STATE)).unwrap();
    forget_poisoned(dir.path()).unwrap();
    assert_eq!(read(dir.path(), POISONED), gone);
}
