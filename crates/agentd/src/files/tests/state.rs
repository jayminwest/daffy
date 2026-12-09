//! The M0 "Tests" of `core/state.md` that need the file tracker. The kill
//! test is M1 (R11); the archive and search tests are M2 (daffy-b1bf).

use std::path::PathBuf;

use daffy_core::log::EventKind;
use daffy_core::log::payloads::ChangeCause;
use daffy_core::tools::{Read, Write};
use daffy_core::{Hash, state};
use serde_json::json;

use super::Agent;

/// The file's hash and the last version's hash.
fn hashes(a: &Agent) -> (Hash, Hash) {
    let file = Hash::of(&std::fs::read(a.path("state.md")).unwrap());
    let (last, _) = a.state_changes().pop().unwrap();
    (file, last.hash)
}

#[test]
fn a_write_to_state_md_commits_state_changed_step_with_step_completed() {
    let mut a = Agent::new();
    a.init_state("# state\n");
    a.step(&Read::default(), &json!({"path": "state.md"})).1.unwrap();
    let (id, out) = a.step(&Write::default(), &json!({"path": "state.md", "content": "# new\n"}));
    out.unwrap();
    let events = a.events();
    let [changed, completed] = &events[events.len() - 2..] else { unreachable!() };
    let EventKind::StateChanged(s) = &changed.kind else { panic!("{changed:?}") };
    assert!(matches!(completed.kind, EventKind::StepCompleted(_)), "{completed:?}");
    assert_eq!((s.cause, s.text.as_deref()), (ChangeCause::Step, Some("# new\n")));
    assert_eq!((changed.step_id, completed.step_id), (Some(id), Some(id)));
    assert_eq!(changed.ts, completed.ts, "one transaction");
    a.assert_rebuild_matches();
}

#[test]
fn a_bash_sed_on_state_md_is_a_state_changed_event() {
    let mut a = Agent::new();
    a.init_state("# state\n- old\n");
    let bash = a.bash();
    let (id, out) = a.step(&bash, &json!({"command": "sed -i.bak 's/old/new/' state.md"}));
    out.unwrap();
    let (last, step) = a.state_changes().pop().unwrap();
    assert_eq!((last.cause, step), (ChangeCause::Step, Some(id)));
    assert_eq!(last.text.as_deref(), Some("# state\n- new\n"));
}

#[test]
fn an_edit_from_a_terminal_while_idle_is_external_with_a_system_item() {
    let mut a = Agent::new();
    a.init_state("# state\n");
    std::fs::write(a.path("state.md"), "# operator\n").unwrap();
    assert_eq!(a.boundary(), vec![a.path("state.md")]);
    let (last, step) = a.state_changes().pop().unwrap();
    assert_eq!(
        (last.cause, step, last.text.as_deref()),
        (ChangeCause::External, None, Some("# operator\n"))
    );
    let items = a.system_items();
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(items[0].contains("state.md"), "{items:?}");
}

#[test]
fn a_step_that_restores_an_earlier_content_has_no_text() {
    let mut a = Agent::new();
    a.init_state("# one\n");
    let bash = a.bash();
    a.step(&bash, &json!({"command": "printf '# two\\n' > state.md"})).1.unwrap();
    a.step(&bash, &json!({"command": "printf '# one\\n' > state.md"})).1.unwrap();
    let changes = a.state_changes();
    assert_eq!(changes.len(), 3, "{changes:?}");
    let (back, _) = &changes[2];
    assert_eq!((back.text.as_ref(), &back.hash), (None, &Hash::of(b"# one\n")));
    let version = a.events().iter().rev().find(|e| e.kind.name() == "state_changed").unwrap().seq;
    assert_eq!(state::text(a.store.db(), version).unwrap(), "# one\n");
    a.assert_rebuild_matches();
}

#[test]
fn an_edit_while_agentd_is_down_is_external_with_a_system_item_at_startup() {
    let mut a = Agent::new();
    a.init_state("# state\n");
    let path = a.path("state.md");
    let mut a = a.restart_after(|| std::fs::write(&path, "# while down\n").unwrap());
    assert_eq!(a.startup(), vec![path]);
    let (last, _) = a.state_changes().pop().unwrap();
    assert_eq!((last.cause, last.text.as_deref()), (ChangeCause::External, Some("# while down\n")));
    assert_eq!(a.system_items().len(), 1);
    let (file, last) = hashes(&a);
    assert_eq!(file, last, "invariant 3");
}

#[test]
fn a_deleted_state_md_holds_the_last_version_after_startup() {
    let mut a = Agent::new();
    a.init_state("# one\n");
    let bash = a.bash();
    a.step(&bash, &json!({"command": "printf '# two\\n' > state.md"})).1.unwrap();
    let path = a.path("state.md");
    let mut a = a.restart_after(|| std::fs::remove_file(&path).unwrap());
    let before = a.events().len();
    assert_eq!(a.startup(), Vec::<PathBuf>::new());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "# two\n");
    assert_eq!(a.events().len(), before, "restore appends nothing");
    let (file, last) = hashes(&a);
    assert_eq!(file, last, "invariant 3");
    // During a run, a deleted file is an empty version, not a restore.
    std::fs::remove_file(&path).unwrap();
    assert_eq!(a.boundary(), vec![path.clone()]);
    assert!(!path.exists());
    a.assert_rebuild_matches();
}

#[test]
fn a_step_change_links_its_version_row_to_the_step() {
    let mut a = Agent::new();
    a.init_state("a");
    let bash = a.bash();
    let (id, out) = a.step(&bash, &json!({"command": "printf b > state.md"}));
    out.unwrap();
    let mut stmt = a
        .store
        .db()
        .prepare("SELECT step_id, cause FROM state_versions ORDER BY version_seq")
        .unwrap();
    let rows: Vec<(Option<i64>, String)> =
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    let id = i64::try_from(id.get()).unwrap();
    assert_eq!(rows, vec![(None, "external".into()), (Some(id), "step".into())]);
}
