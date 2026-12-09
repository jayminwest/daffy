use std::sync::Arc;

use tempfile::TempDir;

use super::*;
use crate::log::payloads::CompactionFailed;
use crate::log::{StepLink, Store};
use crate::{FakeClock, Hash};

fn store() -> (TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        Store::create(&dir.path().join("agent.db"), "pm", Arc::new(FakeClock::default())).unwrap();
    (dir, store)
}

/// Appends the version for `text`, as the file tracker does.
fn version(store: &mut Store, text: &str, cause: ChangeCause, step: StepLink) -> Seq {
    store
        .transaction(|tx| {
            let s = changed(tx.db(), Hash::of(text.as_bytes()), text.into(), cause)?;
            tx.append(NewEvent::new(EventKind::StateChanged(s)).step(step))
        })
        .unwrap()
}

fn payload(store: &Store, seq: Seq) -> StateChanged {
    match store.read(seq..=seq).unwrap().pop().unwrap().kind {
        EventKind::StateChanged(s) => s,
        other => panic!("{other:?}"),
    }
}

type RowOf = (Option<i64>, String, i64, String);

fn row(store: &Store, seq: Seq) -> RowOf {
    store
        .db()
        .query_row(
            "SELECT step_id, hash, size, cause FROM state_versions WHERE version_seq = ?1",
            [int(seq)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
}

#[test]
fn a_return_to_an_earlier_content_has_no_text_and_text_finds_it() {
    let (_dir, mut store) = store();
    let a = version(&mut store, "# a\n", ChangeCause::External, StepLink::None);
    let b = version(&mut store, "# b\n", ChangeCause::External, StepLink::None);
    let again = version(&mut store, "# a\n", ChangeCause::External, StepLink::None);
    assert_eq!(payload(&store, a).text.as_deref(), Some("# a\n"));
    assert_eq!(payload(&store, b).text.as_deref(), Some("# b\n"));
    assert_eq!(payload(&store, again).text, None);
    assert_eq!(text(store.db(), again).unwrap(), "# a\n");
    assert_eq!(text(store.db(), b).unwrap(), "# b\n");
    assert_eq!(last(store.db()).unwrap(), Some(again));
    assert_eq!(row(&store, again).2, 4, "size of the repeated content");
}

#[test]
fn a_repeat_within_one_transaction_has_no_text() {
    let (_dir, mut store) = store();
    let seqs = store
        .transaction(|tx| {
            let mut out = Vec::new();
            for _ in 0..2 {
                let s = changed(tx.db(), Hash::of(b"x"), "x".into(), ChangeCause::External)?;
                out.push(tx.append(NewEvent::new(EventKind::StateChanged(s)))?);
            }
            Ok(out)
        })
        .unwrap();
    assert_eq!(payload(&store, seqs[0]).text.as_deref(), Some("x"));
    assert_eq!(payload(&store, seqs[1]).text, None);
}

#[test]
fn a_row_has_the_step_only_for_a_step_cause() {
    let (_dir, mut store) = store();
    let ext = version(&mut store, "a", ChangeCause::External, StepLink::None);
    let step = version(&mut store, "bc", ChangeCause::Step, StepLink::Of(ext));
    assert_eq!(row(&store, ext), (None, Hash::of(b"a").to_string(), 1, "external".into()));
    assert_eq!(row(&store, step), (Some(int(ext)), Hash::of(b"bc").to_string(), 2, "step".into()));
}

#[test]
fn text_of_an_event_that_is_not_a_version_is_an_error() {
    let (_dir, mut store) = store();
    let failed = CompactionFailed { started: Seq(1), error: "x".into() };
    let stopped = EventKind::CompactionFailed(failed);
    let seq = store.append(NewEvent::new(stopped)).unwrap();
    let err = text(store.db(), seq).unwrap_err();
    assert!(err.to_string().contains("not a state_changed"), "{err}");
    assert!(text(store.db(), Seq(99)).is_err());
    assert_eq!(last(store.db()).unwrap(), None);
}

#[test]
fn init_records_an_existing_file_as_the_first_version() {
    let (dir, mut store) = store();
    let path = dir.path().join("state.md");
    std::fs::write(&path, "# mine\n").unwrap();
    let seq = store.transaction(|tx| init(tx, &path, ToolUser::Agentd)).unwrap();
    let s = payload(&store, seq);
    assert_eq!((s.text.as_deref(), s.cause), (Some("# mine\n"), ChangeCause::External));
    assert_eq!(store.read(..).unwrap().len(), 1, "no system item");
}

#[test]
fn init_with_no_file_writes_an_empty_one() {
    let (dir, mut store) = store();
    let path = dir.path().join("state.md");
    let seq = store.transaction(|tx| init(tx, &path, ToolUser::Agentd)).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"");
    assert_eq!(payload(&store, seq).hash, Hash::of(b""));
    let bad = dir.path().join("no/such/dir/state.md");
    let err = store.transaction(|tx| init(tx, &bad, ToolUser::Agentd)).unwrap_err();
    assert!(err.to_string().contains("no/such/dir"), "{err}");
}

#[test]
fn init_and_restore_touch_the_file_only_as_the_tool_user() {
    // A tool user whose helper does not exist (`tools/tests/identity.rs`).
    let user = ToolUser::Uid {
        uid: 901,
        gid: 901,
        exec: Path::new("/nonexistent/daffy-tool-exec"),
        io: Path::new("/nonexistent/agentd"),
    };
    let (dir, mut store) = store();
    let path = dir.path().join("state.md");
    let err = store.transaction(|tx| init(tx, &path, user)).unwrap_err();
    assert!(err.to_string().contains("cannot run as tool user uid"), "{err}");
    assert!(err.to_string().contains(&path.display().to_string()), "{err}");
    assert!(!path.exists(), "never made as agentd");
    assert_eq!(store.read(..).unwrap().len(), 0, "nothing appended");
    version(&mut store, "one", ChangeCause::External, StepLink::None);
    let err = restore(store.db(), &path, user).unwrap_err();
    assert!(err.to_string().contains("cannot run as tool user uid"), "{err}");
    assert!(!path.exists() && !dir.path().join(".state.md.restore").exists());
}

#[test]
fn restore_writes_the_last_version_to_a_missing_file_and_appends_nothing() {
    let (dir, mut store) = store();
    let path = dir.path().join("state.md");
    assert!(
        !restore(store.db(), &path, ToolUser::Agentd).unwrap(),
        "no version: nothing to restore"
    );
    assert!(!path.exists());
    version(&mut store, "one", ChangeCause::External, StepLink::None);
    version(&mut store, "two", ChangeCause::External, StepLink::None);
    version(&mut store, "one", ChangeCause::External, StepLink::None);
    let before = store.read(..).unwrap().len();
    assert!(restore(store.db(), &path, ToolUser::Agentd).unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one");
    assert_eq!(store.read(..).unwrap().len(), before);
    std::fs::write(&path, "edited").unwrap();
    assert!(!restore(store.db(), &path, ToolUser::Agentd).unwrap(), "an existing file stays");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "edited");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2 + 2, "no temp file left");
}

#[test]
fn a_rebuild_of_1000_versions_is_identical() {
    let (_dir, mut store) = store();
    store
        .transaction(|tx| {
            for i in 0..1000 {
                let text = format!("# v{}\n", i % 300);
                let (cause, step) = if i % 2 == 0 {
                    (ChangeCause::External, StepLink::None)
                } else {
                    (ChangeCause::Step, StepLink::Of(Seq(1)))
                };
                let s = changed(tx.db(), Hash::of(text.as_bytes()), text, cause)?;
                tx.append(NewEvent::new(EventKind::StateChanged(s)).step(step))?;
            }
            Ok(())
        })
        .unwrap();
    let rows: i64 =
        store.db().query_row("SELECT COUNT(*) FROM state_versions", [], |r| r.get(0)).unwrap();
    assert_eq!(rows, 1000);
    assert!(store.projections_match_rebuild().unwrap());
}
