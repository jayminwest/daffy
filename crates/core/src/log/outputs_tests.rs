//! Caps, the cut marker and the output files (`core/log.md`, "Blobs").

use std::fs;

use serde_json::json;

use super::*;
use crate::log::payloads::{InboxDelivered, InboxItem, WakeDecided};
use crate::log::tests::fixture;
use crate::log::{NewEvent, Source, StepLink};
use crate::{Seq, Timestamp};

const CAPS: Caps = Caps { lines: 3, bytes: 20 };

#[test]
fn text_within_both_caps_is_not_cut() {
    assert_eq!(cut("", CAPS), None);
    assert_eq!(cut("a\nb\nc\n", CAPS), None);
    assert_eq!(cut("a\nb\nc", CAPS), None);
    assert_eq!(cut(&"x".repeat(20), CAPS), None);
}

#[test]
fn text_is_cut_at_the_line_cap_when_it_passes_it_first() {
    let c = cut("a\nb\nc\nd\ne", CAPS).unwrap();
    assert_eq!(c, Cut { at: 6, shown: 3, total: 5, unit: CapUnit::Lines });
}

#[test]
fn text_is_cut_at_the_byte_cap_when_it_passes_it_first() {
    let text = format!("{}\nb\nc\nd\n", "a".repeat(30));
    let c = cut(&text, CAPS).unwrap();
    assert_eq!(c, Cut { at: 20, shown: 20, total: 37, unit: CapUnit::Bytes });
    // Over the byte cap with few lines.
    let c = cut(&"x".repeat(21), CAPS).unwrap();
    assert_eq!((c.at, c.unit), (20, CapUnit::Bytes));
}

#[test]
fn a_byte_cut_never_splits_a_character() {
    let text = format!("{}é", "x".repeat(19)); // é is 2 bytes: 19..21
    let c = cut(&text, CAPS).unwrap();
    assert_eq!((c.at, c.shown, c.total), (19, 19, 21));
}

#[test]
fn a_zero_line_cap_cuts_any_text() {
    let caps = Caps { lines: 0, bytes: 100 };
    assert_eq!(cut("", caps), None);
    assert_eq!(cut("a", caps).unwrap(), Cut { at: 0, shown: 0, total: 1, unit: CapUnit::Lines });
}

#[test]
fn the_marker_has_the_spec_form() {
    let c = Cut { at: 6, shown: 3, total: 5, unit: CapUnit::Lines };
    assert_eq!(
        marker(&c, Path::new("/data/outputs/7.txt")),
        "[cut: showed 3 of 5 lines. Full output: /data/outputs/7.txt]"
    );
}

#[test]
fn cap_step_writes_the_full_text_and_returns_what_the_model_sees() {
    let dir = tempfile::tempdir().unwrap();
    let outputs = Outputs::new(dir.path());
    let path = outputs.step_path(Seq(7));
    assert_eq!(path, dir.path().join("outputs/7.txt"));
    let shown = outputs.cap_step(Seq(7), "a\nb\nc\nd\ne".into(), CAPS).unwrap();
    let want = format!("a\nb\nc\n[cut: showed 3 of 5 lines. Full output: {}]", path.display());
    assert_eq!(shown, want);
    assert_eq!(fs::read_to_string(&path).unwrap(), "a\nb\nc\nd\ne");
    // A byte cut mid-line puts the marker on its own line.
    let shown = outputs.cap_step(Seq(8), "x".repeat(25), CAPS).unwrap();
    assert!(shown.starts_with(&format!("{}\n[cut: showed 20 of 25 bytes.", "x".repeat(20))));
}

#[test]
fn cap_step_keeping_last_line_shows_the_status_after_the_marker() {
    let dir = tempfile::tempdir().unwrap();
    let outputs = Outputs::new(dir.path());
    let text = "a\nb\nc\nd\ne\nexit 3";
    let shown = outputs.cap_step_keeping_last_line(Seq(7), text, CAPS).unwrap();
    let want = format!(
        "a\nb\nc\n[cut: showed 3 of 6 lines. Full output: {}]\nexit 3",
        outputs.step_path(Seq(7)).display()
    );
    assert_eq!(shown, want);
    assert_eq!(fs::read_to_string(outputs.step_path(Seq(7))).unwrap(), text);
    // Within the caps: unchanged.
    assert_eq!(
        outputs.cap_step_keeping_last_line(Seq(8), "ok\nexit 0", CAPS).unwrap(),
        "ok\nexit 0"
    );
}

#[test]
fn cap_step_within_the_caps_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let outputs = Outputs::new(dir.path());
    assert_eq!(outputs.cap_step(Seq(7), "ok\n".into(), CAPS).unwrap(), "ok\n");
    assert!(!dir.path().join("outputs").exists());
}

#[test]
fn cap_item_names_the_file_by_the_dedupe_key_hash() {
    let dir = tempfile::tempdir().unwrap();
    let outputs = Outputs::new(dir.path());
    let shown = outputs.cap_item("k1", "x".repeat(30), CAPS).unwrap();
    let path = outputs.item_path("k1");
    let name = format!("item-{}.txt", Hash::of(b"k1").hex());
    assert_eq!(path, dir.path().join("outputs").join(name));
    assert!(shown.ends_with(&format!("Full output: {}]", path.display())));
    assert_eq!(fs::read_to_string(path).unwrap(), "x".repeat(30));
}

fn item(key: &str) -> NewEvent {
    NewEvent::new(EventKind::InboxReceived(InboxItem {
        source: Source::new("cli"),
        sender: None,
        sent_at: Timestamp(0),
        dedupe_key: key.into(),
        body: "hi".into(),
        meta: json!({}),
        ambient: false,
    }))
}

fn touch(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "x").unwrap();
}

#[test]
fn gc_deletes_each_file_no_event_at_or_after_the_head_refers_to() {
    let (fx, mut store) = fixture();
    let data = fx.path.parent().unwrap();
    let outputs = Outputs::new(data);
    let resumed = || {
        NewEvent::new(EventKind::AgentResumed(crate::log::payloads::AgentResumed {
            by: crate::log::payloads::PauseBy::Operator,
        }))
    };
    let old_step = store.append(resumed().step(StepLink::This)).unwrap();
    let delivered = store.append(item("delivered")).unwrap();
    let dropped = store.append(item("dropped")).unwrap();
    store.append(item("pending")).unwrap();
    let in_envelope = store.append(item("in-envelope")).unwrap();
    store
        .append(NewEvent::new(EventKind::InboxDelivered(InboxDelivered {
            items: vec![delivered],
            now: Timestamp(0),
            more: 0,
            text: String::new(),
        })))
        .unwrap();
    store
        .append(NewEvent::new(EventKind::WakeDecided(WakeDecided {
            item: dropped,
            verdict: WakeVerdict::Drop,
            reason: "noise".into(),
        })))
        .unwrap();
    let head = store.append(resumed().step(StepLink::This)).unwrap();
    store.append(resumed().step(StepLink::Of(head))).unwrap();
    store
        .append(NewEvent::new(EventKind::InboxDelivered(InboxDelivered {
            items: vec![in_envelope],
            now: Timestamp(0),
            more: 0,
            text: String::new(),
        })))
        .unwrap();
    store.append(item("new")).unwrap();

    let kept = [
        outputs.step_path(head),
        outputs.item_path("pending"),
        outputs.item_path("in-envelope"),
        outputs.item_path("new"),
    ];
    let gone = [
        outputs.step_path(old_step),
        outputs.item_path("delivered"),
        outputs.item_path("dropped"),
        data.join("outputs/stray.txt"),
    ];
    for p in kept.iter().chain(&gone) {
        touch(p);
    }
    assert_eq!(outputs.gc(&store, head).unwrap(), gone.len());
    for p in &kept {
        assert!(p.exists(), "{} must stay", p.display());
    }
    for p in &gone {
        assert!(!p.exists(), "{} must go", p.display());
    }
}

#[test]
fn gc_without_output_directories_does_nothing() {
    let (fx, store) = fixture();
    assert_eq!(Outputs::new(fx.path.parent().unwrap()).gc(&store, Seq(0)).unwrap(), 0);
}

#[test]
fn gc_leaves_the_files_of_background_jobs_to_the_watch() {
    let (fx, mut store) = fixture();
    let data = fx.path.parent().unwrap();
    let outputs = Outputs::new(data);
    let old = store.append(item("old")).unwrap();
    let head = store.append(item("later")).unwrap();
    let job = data.join("bg").join(old.to_string()).join("output");
    touch(&job);
    assert_eq!(outputs.gc(&store, head).unwrap(), 0);
    assert!(job.exists(), "the watch removes a job's files once its item is in the log");
}
