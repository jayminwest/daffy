//! Blob behavior against a real SQLite file (`core/log.md`, "Tests", the
//! blob items).

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::json;

use crate::log::payloads::{
    CompactionCompleted, EffectPolicy, FileView, ModelId, Outcome, OutputBody, Prefix,
    StepCompleted, StepKind, StepOutput, StepStarted, ToolCall, ToolOutput,
};
use crate::log::tests::fixture;
use crate::log::{Caps, EventKind, NewEvent, Outputs, StepLink, Store};
use crate::units::Size;
use crate::{FakeClock, Hash, Seq};

const CAPS: Caps = Caps { lines: 2000, bytes: 50 * 1024 };
const THRESHOLD: Size = Size(4 * 1024);

fn started(name: &str) -> NewEvent {
    NewEvent::new(EventKind::StepStarted(StepStarted {
        kind: StepKind::Tool {
            name: name.into(),
            call: ToolCall { model_step: Seq(1), tool_use_id: "toolu_1".into() },
        },
        input: json!({}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    }))
    .step(StepLink::This)
}

fn completed(step: Seq, body: OutputBody, view: Option<FileView>) -> NewEvent {
    NewEvent::new(EventKind::StepCompleted(StepCompleted {
        outcome: Outcome::Ok,
        output: StepOutput::Tool(ToolOutput { body, is_error: false, view, blocked_by: None }),
        duration_ms: 5,
        verified: false,
    }))
    .step(StepLink::Of(step))
}

fn view(bytes: &[u8]) -> FileView {
    FileView {
        path: "/work/notes.md".into(),
        hash: crate::log::payloads::FileHash::Content(Hash::of(bytes)),
        size: bytes.len() as u64,
        mtime: 1,
        git: None,
    }
}

/// One tool step as the step runner writes it: cap, then the body and the
/// `step_completed` in one transaction. Returns the step id and its body.
fn tool_step(
    store: &mut Store,
    outputs: &Outputs,
    text: &str,
    view: Option<FileView>,
) -> (Seq, OutputBody) {
    let step = store.append(started("read")).unwrap();
    let shown = outputs.cap_step(step, text.to_owned(), CAPS).unwrap();
    let body = store
        .transaction(|tx| {
            let body = tx.output_body(shown, THRESHOLD)?;
            tx.append(completed(step, body.clone(), view))?;
            Ok(body)
        })
        .unwrap();
    (step, body)
}

/// A compaction end: `compaction_completed` and `gc_blobs` in one transaction.
fn compact(store: &mut Store, new_head: Seq) -> usize {
    store
        .transaction(|tx| {
            tx.append(NewEvent::new(EventKind::CompactionCompleted(CompactionCompleted {
                started: new_head,
                new_head,
                prefix: Prefix {
                    definition: "v1".into(),
                    model: ModelId("m".into()),
                    upstream: None,
                    thinking: None,
                    cache_ttl: "1h".into(),
                    reasoning: None,
                    identity: "pm".into(),
                    tools: "[]".into(),
                    system: None,
                    plugin: None,
                },
                state_version: new_head,
                handoff: "h".into(),
                fork_steps: 0,
                tokens: None,
            })))?;
            tx.gc_blobs(new_head)
        })
        .unwrap()
}

fn blob_rows(path: &Path) -> i64 {
    let conn = Connection::open(path).unwrap();
    conn.query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0)).unwrap()
}

fn blob_of(body: &OutputBody) -> Hash {
    match body {
        OutputBody::Blob { blob, .. } => blob.clone(),
        OutputBody::Text { .. } | OutputBody::Image { .. } => panic!("want a blob ref, got text"),
    }
}

#[test]
fn a_100kb_output_is_cut_stored_as_seen_and_kept_in_full() {
    let (fx, mut store) = fixture();
    let outputs = Outputs::new(fx.path.parent().unwrap());
    let full = format!("{}\n", "x".repeat(63)).repeat(1600);
    assert!(full.len() > 100_000);
    let (step, body) = tool_step(&mut store, &outputs, &full, None);

    let path = outputs.step_path(step);
    let blob = blob_of(&body);
    let seen = String::from_utf8(store.get_blob(&blob).unwrap().unwrap()).unwrap();
    let marker =
        format!("[cut: showed 51200 of {} bytes. Full output: {}]", full.len(), path.display());
    assert!(seen.ends_with(&marker), "{seen}");
    assert!(full.starts_with(&seen[..seen.len() - marker.len() - 1]));
    assert_eq!(body, OutputBody::Blob { blob: Hash::of(seen.as_bytes()), size: seen.len() as u64 });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), full);
}

#[test]
fn output_within_the_threshold_stays_in_the_event() {
    let (fx, mut store) = fixture();
    let outputs = Outputs::new(fx.path.parent().unwrap());
    let small = "a".repeat(4 * 1024);
    let (step, body) = tool_step(&mut store, &outputs, &small, None);
    assert_eq!(body, OutputBody::Text { text: small });
    assert_eq!(blob_rows(&fx.path), 0);
    assert!(!outputs.step_path(step).exists());
}

#[test]
fn two_reads_of_an_unchanged_file_store_one_blob() {
    let (fx, mut store) = fixture();
    let outputs = Outputs::new(fx.path.parent().unwrap());
    let file = "y".repeat(10 * 1024);
    let (_, a) = tool_step(&mut store, &outputs, &file, Some(view(file.as_bytes())));
    let (_, b) = tool_step(&mut store, &outputs, &file, Some(view(file.as_bytes())));
    assert_eq!(a, b);
    assert_eq!(blob_rows(&fx.path), 1);
}

#[test]
fn compaction_past_a_read_deletes_its_blob_and_keeps_its_file_view() {
    let (fx, mut store) = fixture();
    let outputs = Outputs::new(fx.path.parent().unwrap());
    let file = "z".repeat(10 * 1024);
    let (step, body) = tool_step(&mut store, &outputs, &file, Some(view(file.as_bytes())));
    let head = store.last().unwrap().unwrap().seq.next();
    assert_eq!(compact(&mut store, head), 1);
    assert_eq!(store.get_blob(&blob_of(&body)).unwrap(), None);
    let events = store.read(step..head).unwrap();
    let EventKind::StepCompleted(c) = &events[1].kind else { panic!("want step_completed") };
    let StepOutput::Tool(t) = &c.output else { panic!("want a tool output") };
    assert_eq!(t.view, Some(view(file.as_bytes())));
    store.check_integrity().unwrap();
}

#[test]
fn compaction_keeps_a_blob_that_an_event_after_the_new_head_refers_to() {
    let (fx, mut store) = fixture();
    let outputs = Outputs::new(fx.path.parent().unwrap());
    let (_, old) = tool_step(&mut store, &outputs, &"o".repeat(8 * 1024), None);
    let (step, new) = tool_step(&mut store, &outputs, &"n".repeat(8 * 1024), None);
    assert_eq!(compact(&mut store, step), 1);
    assert_eq!(store.get_blob(&blob_of(&old)).unwrap(), None);
    assert!(store.get_blob(&blob_of(&new)).unwrap().is_some());
    assert_eq!(store.head().unwrap(), step);
    store.check_integrity().unwrap();
}

#[test]
fn a_blob_shared_by_events_before_and_after_the_head_stays() {
    let (fx, mut store) = fixture();
    let outputs = Outputs::new(fx.path.parent().unwrap());
    let text = "s".repeat(8 * 1024);
    tool_step(&mut store, &outputs, &text, None);
    let (step, body) = tool_step(&mut store, &outputs, &text, None);
    assert_eq!(compact(&mut store, step), 0);
    assert!(store.get_blob(&blob_of(&body)).unwrap().is_some());
}

/// A `read` of an image as the step runner writes it: the text in the
/// event, the image bytes in `blobs`.
fn image_step(store: &mut Store, text: &str, bytes: &[u8]) -> (Seq, OutputBody) {
    let step = store.append(started("read")).unwrap();
    let image = crate::tools::Image { media_type: "image/png".into(), bytes: bytes.to_vec() };
    let body = store
        .transaction(|tx| {
            let body = tx.image_body(text.to_owned(), &image)?;
            tx.append(completed(step, body.clone(), Some(view(bytes))))?;
            Ok(body)
        })
        .unwrap();
    (step, body)
}

#[test]
fn an_image_is_a_blob_of_raw_bytes_and_the_event_holds_its_hash() {
    let (fx, mut store) = fixture();
    // Small, under the threshold: an image is a blob all the same.
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    let (step, body) = image_step(&mut store, "a.png\nimage image/png, 16 bytes", &png);
    let want = OutputBody::Image {
        text: "a.png\nimage image/png, 16 bytes".into(),
        image: Hash::of(&png),
        media_type: "image/png".into(),
        size: 16,
    };
    assert_eq!(body, want);
    assert_eq!(store.get_blob(&Hash::of(&png)).unwrap(), Some(png.clone()));
    assert_eq!(blob_rows(&fx.path), 1);
    // A reread adds no row, and the event reads back as written.
    image_step(&mut store, "a.png\nimage image/png, 16 bytes", &png);
    assert_eq!(blob_rows(&fx.path), 1);
    let events = store.read(step..=step.next()).unwrap();
    let EventKind::StepCompleted(c) = &events[1].kind else { panic!("want step_completed") };
    let StepOutput::Tool(t) = &c.output else { panic!("want a tool output") };
    assert_eq!(t.body, want);
    store.check_integrity().unwrap();
}

#[test]
fn compaction_past_a_read_of_an_image_deletes_its_blob() {
    let (fx, mut store) = fixture();
    let png = b"\x89PNG\r\n\x1a\nimage bytes".to_vec();
    image_step(&mut store, "a.png", &png);
    let head = store.last().unwrap().unwrap().seq.next();
    assert_eq!(compact(&mut store, head), 1);
    assert_eq!(store.get_blob(&Hash::of(&png)).unwrap(), None);
    assert_eq!(blob_rows(&fx.path), 0);
    store.check_integrity().unwrap();
}

#[test]
fn a_missing_image_blob_after_the_head_fails_check_integrity() {
    let (fx, mut store) = fixture();
    image_step(&mut store, "a.png", b"\x89PNG\r\n\x1a\nimage bytes");
    drop(store);
    let conn = Connection::open(&fx.path).unwrap();
    conn.execute("DELETE FROM blobs", []).unwrap();
    drop(conn);
    let store = Store::open(&fx.path, fx.clock.clone()).unwrap();
    assert_eq!(store.check_integrity().unwrap_err().code(), "db_corrupt");
}

#[test]
fn head_is_zero_before_any_compaction() {
    let (_fx, store) = fixture();
    assert_eq!(store.head().unwrap(), Seq(0));
}

/// core/log.md: a blob that an event after the head refers to is deleted,
/// then agentd exits with code 7 at start.
#[test]
fn a_missing_blob_after_the_head_fails_check_integrity() {
    let (fx, mut store) = fixture();
    let outputs = Outputs::new(fx.path.parent().unwrap());
    let (_, body) = tool_step(&mut store, &outputs, &"m".repeat(8 * 1024), None);
    drop(store);
    let conn = Connection::open(&fx.path).unwrap();
    conn.execute("DELETE FROM blobs", []).unwrap();
    drop(conn);
    let store = Store::open(&fx.path, fx.clock.clone()).unwrap();
    let err = store.check_integrity().unwrap_err();
    assert_eq!(err.code(), "db_corrupt");
    assert!(err.to_string().contains(blob_of(&body).as_str()), "{err}");
}

#[test]
fn a_blob_with_other_bytes_fails_check_integrity() {
    let (fx, mut store) = fixture();
    let outputs = Outputs::new(fx.path.parent().unwrap());
    tool_step(&mut store, &outputs, &"b".repeat(8 * 1024), None);
    drop(store);
    let conn = Connection::open(&fx.path).unwrap();
    conn.execute("UPDATE blobs SET bytes = x'00'", []).unwrap();
    drop(conn);
    let store = Store::open(&fx.path, fx.clock.clone()).unwrap();
    let err = store.check_integrity().unwrap_err();
    assert_eq!(err.code(), "db_corrupt");
    assert!(err.to_string().contains("other bytes"), "{err}");
}

const CHILD_DB: &str = "DAFFY_TEST_BLOB_KILL_DB";

/// Run by [`a_kill_before_the_commit_leaves_neither_blob_nor_event`] in a
/// child process: puts a blob and appends its `step_completed`, then dies
/// before the commit.
#[test]
#[ignore = "child process of a_kill_before_the_commit_leaves_neither_blob_nor_event"]
fn child_dies_between_blob_and_commit() {
    let Some(path) = std::env::var_os(CHILD_DB) else { return };
    let mut store = Store::open(Path::new(&path), Arc::new(FakeClock::default())).unwrap();
    let step = Seq(1);
    let _ = store.transaction(|tx| -> crate::log::Result<()> {
        let body = tx.output_body("k".repeat(8 * 1024), THRESHOLD)?;
        tx.append(completed(step, body, None))?;
        std::process::abort();
    });
}

/// core/log.md: a kill between the blob insert and the `step_completed`
/// commit leaves neither one after restart.
#[test]
fn a_kill_before_the_commit_leaves_neither_blob_nor_event() {
    let (fx, mut store) = fixture();
    let step = store.append(started("bash")).unwrap();
    assert_eq!(step, Seq(1));
    drop(store);
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "log::blobs::tests::child_dies_between_blob_and_commit", "--ignored"])
        .env(CHILD_DB, &fx.path)
        .status()
        .unwrap();
    assert!(!status.success(), "the child must die before it commits");
    let store = Store::open(&fx.path, fx.clock.clone()).unwrap();
    store.check_integrity().unwrap();
    assert_eq!(store.read(..).unwrap().len(), 1);
    assert_eq!(blob_rows(&fx.path), 0);
}

/// daffy-2445: a secret in a blob is the model's context while the blob is
/// in the tail (`conflict`, not `not_found`); the compaction that moves the
/// head past it deletes the blob, and nothing is left to purge.
#[test]
fn a_secret_in_a_tail_blob_is_in_the_tail_and_goes_with_the_compaction() {
    let (fx, mut store) = fixture();
    let outputs = Outputs::new(fx.path.parent().unwrap());
    let text = format!("{}sk-blob-1\n", "x".repeat(8 * 1024));
    let (step, body) = tool_step(&mut store, &outputs, &text, None);
    blob_of(&body);
    assert!(store.in_tail("sk-blob-1").unwrap());
    assert_eq!(store.purge("sk-blob-1", "leak").unwrap(), None);
    assert!(!store.in_tail("sk-other").unwrap());
    compact(&mut store, step.next().next());
    assert_eq!(blob_rows(&fx.path), 0);
    assert!(!store.in_tail("sk-blob-1").unwrap());
    assert_eq!(store.purge("sk-blob-1", "leak").unwrap(), None);
}
