use daffy_core::compaction::fork_source;
use daffy_core::log::{Event, EventKind, Source};
use daffy_core::timefmt::Zone;
use daffy_core::{Seq, Timestamp};
use serde_json::{Value as Json, json};

use super::check;
use crate::script;

fn event(seq: u64, source: Source, kind: EventKind) -> Event {
    Event { seq: Seq(seq), ts: Timestamp(0), kind, source, step_id: None }
}

fn of<T: serde::de::DeserializeOwned>(j: Json) -> T {
    serde_json::from_value(j).unwrap()
}

fn agentd(seq: u64, kind: EventKind) -> Event {
    event(seq, Source::agentd(), kind)
}

/// A log with one compaction (started at 4) whose fork ended with
/// `final_text`, then `archive` items and `compaction_completed`.
fn log(final_text: &str, archive: &[&str], new_head: u64) -> Vec<Event> {
    let fork = fork_source(Seq(4));
    let mut events = vec![
        agentd(
            1,
            EventKind::StateChanged(of(
                json!({"hash": daffy_core::Hash::of(b""), "text": "", "cause": "external"}),
            )),
        ),
        agentd(
            2,
            EventKind::InboxDelivered(of(json!({"items": [], "now": 0, "more": 0, "text": "x"}))),
        ),
        agentd(
            3,
            EventKind::InboxDelivered(of(json!({"items": [], "now": 0, "more": 0, "text": "y"}))),
        ),
        agentd(
            4,
            EventKind::CompactionStarted(of(
                json!({"reason": "threshold", "old_head": 1, "model": "m"}),
            )),
        ),
        event(
            5,
            fork.clone(),
            EventKind::StepCompleted(of(json!({
                "outcome": "ok",
                "output": {"type": "model", "id": "r", "content": [{"type": "text", "text": final_text}], "stop_reason": "end_turn", "usage": {"input_tokens": 1, "output_tokens": 1, "cache_read_tokens": 0, "cache_write_tokens": 0}},
                "duration_ms": 0,
                "verified": false,
            }))),
        ),
    ];
    let mut seq = 6;
    for text in archive {
        events.push(event(
            seq,
            fork.clone(),
            EventKind::ArchiveAdded(of(json!({"text": text, "from_version": 1}))),
        ));
        seq += 1;
    }
    events.push(agentd(seq, EventKind::CompactionCompleted(of(json!({
        "started": 4,
        "new_head": new_head,
        "prefix": {"definition": "d", "model": "m", "cache_ttl": "5m", "identity": "i", "tools": "[]"},
        "state_version": 1,
        "handoff": "h",
        "fork_steps": 1,
    })))));
    events
}

fn errors(events: &[Event]) -> Vec<String> {
    let def = daffy_core::definition::parse(script::DEFINITION).unwrap();
    let mut errors = Vec::new();
    check(events, &def, &Zone::utc(), &mut errors);
    errors
}

const FINAL: &str = "<archive>one</archive><archive>two</archive><handoff>go on</handoff>";

#[test]
fn a_completed_compaction_with_its_archive_items_and_a_cut_passes() {
    assert_eq!(errors(&log(FINAL, &["one", "two"], 2)), Vec::<String>::new());
    assert_eq!(errors(&log(FINAL, &["one", "two"], 4)), Vec::<String>::new());
    let e = errors(&log(
        script::FORK_FINAL,
        &["the timer ticked once", "notes.txt holds the edits"],
        4,
    ));
    assert_eq!(e, Vec::<String>::new());
}

#[test]
fn a_missing_archive_item_fails() {
    let e = errors(&log(FINAL, &["one"], 4));
    assert!(e.iter().any(|e| e.contains("archive_added")), "{e:?}");
}

#[test]
fn a_new_head_that_is_not_a_cut_fails() {
    let e = errors(&log(FINAL, &["one", "two"], 3));
    assert!(e.iter().any(|e| e.contains("new_head 3")), "{e:?}");
}

#[test]
fn a_second_compaction_while_one_is_open_fails() {
    let mut events = log(FINAL, &["one", "two"], 4);
    events.truncate(5);
    events.push(agentd(
        6,
        EventKind::CompactionStarted(of(
            json!({"reason": "operator", "old_head": 1, "model": "m"}),
        )),
    ));
    let e = errors(&events);
    assert!(e.iter().any(|e| e.contains("compaction invariant 1")), "{e:?}");
}

#[test]
fn an_archive_item_without_its_completion_fails() {
    let mut events = log(FINAL, &["one", "two"], 4);
    events.pop();
    let e = errors(&events);
    assert!(e.iter().any(|e| e.contains("compaction invariant 7")), "{e:?}");
}
