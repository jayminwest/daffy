//! The "Failures" table of `agentd/files.md`, and edge cases of the guard.

use daffy_core::log::payloads::{ChangeCause, FileHash};
use daffy_core::tools::{Edit, Files as _, PlainFiles, Read, Write};
use daffy_core::{FakeClock, Hash, Seq};
use serde_json::json;
use std::path::PathBuf;

use super::{Agent, set_mtime};

#[test]
fn a_change_with_the_same_size_and_mtime_is_caught_by_the_guard_only() {
    let mut a = Agent::new();
    let file = a.path("a.txt");
    std::fs::write(&file, "aaa").unwrap();
    set_mtime(&file, FakeClock::START);
    a.step(&Read::default(), &json!({"path": "a.txt"})).1.unwrap();
    std::fs::write(&file, "bbb").unwrap();
    set_mtime(&file, FakeClock::START);
    assert_eq!(a.boundary(), Vec::<PathBuf>::new());
    let (_, out) = a.step(&Edit::default(), &json!({"path": "a.txt", "old": "bbb", "new": "c"}));
    let err = out.unwrap_err().0;
    assert!(err.contains("changed since you last read it at 2026-01-01 00:00 +00:00"), "{err}");
    assert!(err.contains("(outside your steps)"), "{err}");
}

#[test]
fn a_touch_with_the_same_content_is_no_change() {
    let mut a = Agent::new();
    let file = a.path("a.txt");
    std::fs::write(&file, "same").unwrap();
    a.step(&Read::default(), &json!({"path": "a.txt"})).1.unwrap();
    set_mtime(&file, FakeClock::START);
    assert_eq!(a.boundary(), Vec::<PathBuf>::new());
    a.step(&Edit::default(), &json!({"path": "a.txt", "old": "same", "new": "new"})).1.unwrap();
}

#[test]
fn a_deleted_file_is_gone_and_a_recreated_one_has_no_old_hash() {
    let mut a = Agent::new();
    let file = a.path("a.txt");
    std::fs::write(&file, "x").unwrap();
    a.step(&Read::default(), &json!({"path": "a.txt"})).1.unwrap();
    std::fs::remove_file(&file).unwrap();
    assert_eq!(a.boundary(), vec![file.clone()]);
    assert_eq!(a.boundary(), Vec::<PathBuf>::new());
    let (_, out) = a.step(&Edit::default(), &json!({"path": "a.txt", "old": "x", "new": "y"}));
    assert!(out.unwrap_err().0.contains("does not exist"));
    std::fs::write(&file, "back").unwrap();
    assert_eq!(a.boundary(), vec![file.clone()]);
    let changes = a.file_changes();
    let (gone, back) = (&changes[0].0, &changes[1].0);
    assert_eq!(
        (gone.old_hash.clone(), gone.new_hash.clone()),
        (Some(FileHash::Content(Hash::of(b"x"))), None)
    );
    assert_eq!(
        (back.old_hash.clone(), back.new_hash.clone()),
        (None, Some(FileHash::Content(Hash::of(b"back"))))
    );
    assert_eq!(a.system_items().len(), 2);
    a.assert_rebuild_matches();
}

#[test]
fn a_file_over_max_hash_bytes_is_tracked_by_size_and_mtime() {
    let mut a = Agent::with(|c| c.max_hash_bytes = 4);
    let file = a.path("big.txt");
    std::fs::write(&file, "0123456789").unwrap();
    set_mtime(&file, FakeClock::START);
    let view = a.step(&Read::default(), &json!({"path": "big.txt"})).1.unwrap().view.unwrap();
    let mtime = FakeClock::START.as_millis() * 1_000_000;
    assert_eq!(view.hash, FileHash::SizeMtime { size: 10, mtime });
    assert_eq!(view.hash.to_string(), format!("size:10:mtime:{mtime}"));
    // A new mtime is a new hash, with the same content.
    set_mtime(&file, daffy_core::Timestamp(FakeClock::START.as_millis() + 1_000));
    assert_eq!(a.boundary(), vec![file.clone()]);
    let (_, out) = a.step(&Write::default(), &json!({"path": "big.txt", "content": "9876543210"}));
    assert!(out.unwrap_err().0.contains("changed since you last read it"));
    a.step(&Read::default(), &json!({"path": "big.txt"})).1.unwrap();
    a.step(&Write::default(), &json!({"path": "big.txt", "content": "9876543210"})).1.unwrap();
}

#[test]
fn state_md_is_tracked_with_no_view_and_gone_is_an_empty_version() {
    let mut a = Agent::new();
    // No row and no file: nothing to record.
    assert_eq!(a.boundary(), Vec::<PathBuf>::new());
    std::fs::write(a.path("state.md"), "# s\n").unwrap();
    assert_eq!(a.boundary(), vec![a.path("state.md")]);
    std::fs::remove_file(a.path("state.md")).unwrap();
    assert_eq!(a.boundary(), vec![a.path("state.md")]);
    assert_eq!(a.boundary(), Vec::<PathBuf>::new());
    let changes = a.state_changes();
    let texts: Vec<_> = changes.iter().map(|(s, _)| (s.text.clone().unwrap(), s.cause)).collect();
    assert_eq!(
        texts,
        vec![("# s\n".into(), ChangeCause::External), (String::new(), ChangeCause::External)]
    );
    assert_eq!(changes[1].0.hash, Hash::of(b""));
    assert!(a.system_items().iter().all(|s| s.contains("state.md")));
    a.assert_rebuild_matches();
}

#[test]
fn an_edit_of_state_md_after_a_read_is_a_view_and_a_state_changed_step() {
    let mut a = Agent::new();
    a.init_state("# state\n");
    a.step(&Read::default(), &json!({"path": "state.md"})).1.unwrap();
    let (id, out) =
        a.step(&Edit::default(), &json!({"path": "state.md", "old": "state", "new": "plan"}));
    out.unwrap();
    let (last, step) = a.state_changes().pop().unwrap();
    assert_eq!(
        (last.cause, step, last.text.as_deref()),
        (ChangeCause::Step, Some(id), Some("# plan\n"))
    );
    assert_eq!(a.boundary(), Vec::<PathBuf>::new());
    // The view is current, so a second edit runs.
    a.step(&Edit::default(), &json!({"path": "state.md", "old": "plan", "new": "goal"})).1.unwrap();
    a.assert_rebuild_matches();
}

#[test]
fn a_view_of_a_missing_or_special_file_names_the_path() {
    let a = Agent::new();
    let err = a.tracker.view(&a.path("nope"), Seq(1)).unwrap_err();
    assert!(err.starts_with("cannot view "), "{err}");
    std::fs::create_dir(a.path("d")).unwrap();
    let err = a.tracker.view(&a.path("d"), Seq(1)).unwrap_err();
    assert!(err.ends_with("is not a regular file"), "{err}");
    // PlainFiles still serves tools with no tracker.
    std::fs::write(a.path("p"), "p").unwrap();
    assert!(PlainFiles.view(&a.path("p"), Seq(1)).is_ok());
}
