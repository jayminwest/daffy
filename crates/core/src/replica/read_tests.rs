//! The dashboard's reads of a replica, on a replica that came from an
//! agent's log through a push.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::log::payloads::{
    EffectPolicy, InboxDelivered, InboxItem, Outcome, OutputBody, StepCompleted, StepKind,
    StepOutput, StepStarted, TimerSet, ToolCall, ToolOutput, WakeDecided, WakeVerdict,
};
use crate::log::{NewEvent, Source, StepLink, Store};
use crate::replica::{After, Replica, batch};
use crate::units::Size;
use crate::{Clock, FakeClock, Seq};

fn item(body: &str) -> NewEvent {
    NewEvent::new(EventKind::InboxReceived(InboxItem {
        source: Source::new("cli"),
        sender: Some("me".into()),
        sent_at: FakeClock::START,
        dedupe_key: format!("k-{body}"),
        body: body.into(),
        meta: json!({}),
        ambient: false,
    }))
}

/// A tool step whose output is a blob of `text`; its `step_completed`.
fn blob_step(store: &mut Store, text: &str) -> Seq {
    let tool = StepKind::Tool {
        name: "read".into(),
        call: ToolCall { model_step: Seq(1), tool_use_id: "t".into() },
    };
    let started =
        StepStarted { kind: tool, input: json!({}), policy: EffectPolicy::Rerun, attempt: 1 };
    let step = store.append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This));
    let step = step.unwrap();
    store
        .transaction(|tx| {
            let body = tx.output_body(text.to_owned(), Size(16))?;
            assert!(matches!(body, OutputBody::Blob { .. }), "want a blob");
            let output = ToolOutput { body, is_error: false, view: None, blocked_by: None };
            let done = StepCompleted {
                outcome: Outcome::Ok,
                output: StepOutput::Tool(output),
                duration_ms: 1,
                verified: false,
            };
            tx.append(NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(step)))
        })
        .unwrap()
}

#[test]
fn an_agent_with_no_replica_has_nothing_and_no_file_is_made() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pm.db");
    assert_eq!(log_page(&path, &LogFilter::default(), None, 10).unwrap(), vec![]);
    assert_eq!(last(&path).unwrap(), None);
    assert_eq!(event(&path, Seq(1), 10).unwrap(), None);
    assert!(waiting(&path, 10).unwrap().is_empty() && timers(&path).unwrap().is_empty());
    assert!(!path.exists());
}

/// A replica with: 1 pending item, 2 deferred item, 3 its wake, 4 dropped
/// item, 5 its wake, 6 a timer, 7-8 a tool step with a blob.
struct Fx {
    _dir: tempfile::TempDir,
    clock: Arc<FakeClock>,
    path: std::path::PathBuf,
    text: String,
    fire_at: crate::Timestamp,
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let path = dir.path().join("pm.db");
    let mut log = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
    log.append(item("the deploy failed")).unwrap();
    let lunch = log.append(item("lunch at noon")).unwrap();
    let wake = WakeDecided { item: lunch, verdict: WakeVerdict::Defer, reason: "later".into() };
    log.append(NewEvent::new(EventKind::WakeDecided(wake))).unwrap();
    let dropped = log.append(item("spam")).unwrap();
    let wake = WakeDecided { item: dropped, verdict: WakeVerdict::Drop, reason: "spam".into() };
    log.append(NewEvent::new(EventKind::WakeDecided(wake))).unwrap();
    let fire_at = crate::Timestamp(FakeClock::START.as_millis() + 60_000);
    let timer = TimerSet { fire_at, repeat: Some("1d".into()), reason: "standup".into() };
    log.append(NewEvent::new(EventKind::TimerSet(timer)).step(StepLink::This)).unwrap();
    clock.advance(Duration::from_secs(5));
    let text = "deploy output ".repeat(20);
    assert_eq!(blob_step(&mut log, &text), Seq(8));
    let mut replica = Replica::create(&path, 1, clock.clone()).unwrap();
    replica.accept("pm", &batch(&log, &After::start(), 1 << 20).unwrap()).unwrap();
    Fx { _dir: dir, clock, path, text, fire_at }
}

fn seqs(events: Vec<Event>) -> Vec<u64> {
    events.into_iter().map(|e| e.seq.get()).collect()
}

#[test]
fn a_log_page_is_newest_first_before_a_seq_and_filtered_by_kind_and_words() {
    let f = fx();
    let page = |filter: &LogFilter, before: Option<u64>, n: u32| {
        seqs(log_page(&f.path, filter, before.map(Seq), n).unwrap())
    };
    let all = LogFilter::default();
    assert_eq!(page(&all, None, 3), [8, 7, 6], "newest first");
    assert_eq!(page(&all, Some(3), 10), [2, 1], "a page back");
    let inbox = LogFilter { kinds: vec!["inbox_received".into()], text: String::new() };
    assert_eq!(page(&inbox, None, 10), [4, 2, 1]);
    let words = LogFilter { kinds: Vec::new(), text: "deploy".into() };
    assert_eq!(page(&words, None, 10), [1], "the blob's text is not in the index");
    let both = LogFilter { kinds: vec!["timer_set".into()], text: "deploy".into() };
    assert_eq!(page(&both, None, 10), Vec::<u64>::new());
    // Search syntax is no syntax: quotes and operators are words.
    let odd = LogFilter { kinds: Vec::new(), text: "\"deploy OR".into() };
    assert_eq!(page(&odd, None, 10), Vec::<u64>::new());
}

#[test]
fn the_last_event_the_waiting_items_and_the_pending_timers() {
    let f = fx();
    assert_eq!(last(&f.path).unwrap(), Some(("step_completed".into(), f.clock.now())));
    let waits = waiting(&f.path, 10).unwrap();
    let got: Vec<_> =
        waits.iter().map(|w| (w.seq.get(), w.status.as_str(), w.item.body.as_str())).collect();
    assert_eq!(got, [(1, "pending", "the deploy failed"), (2, "deferred", "lunch at noon")]);
    assert_eq!(waiting(&f.path, 1).unwrap().len(), 1);
    let t = Timer {
        seq: Seq(6),
        fire_at: f.fire_at,
        repeat: Some("1d".into()),
        reason: "standup".into(),
    };
    assert_eq!(timers(&f.path).unwrap(), [t]);
}

#[test]
fn an_event_comes_with_the_head_of_its_blob() {
    let f = fx();
    let (e, blobs) = event(&f.path, Seq(8), 5).unwrap().unwrap();
    assert_eq!((e.seq, e.kind.name()), (Seq(8), "step_completed"));
    assert_eq!(blobs.len(), 1);
    assert_eq!((blobs[0].size, blobs[0].head.as_slice()), (f.text.len() as u64, &b"deplo"[..]));
    let (e, blobs) = event(&f.path, Seq(1), 5).unwrap().unwrap();
    assert_eq!((e.kind.name(), blobs.len()), ("inbox_received", 0));
    assert_eq!(event(&f.path, Seq(99), 5).unwrap(), None);
}

fn from(source: &str, body: &str) -> NewEvent {
    NewEvent::new(EventKind::InboxReceived(InboxItem {
        source: Source::new(source),
        sender: None,
        sent_at: FakeClock::START,
        dedupe_key: format!("k-{body}"),
        body: body.into(),
        meta: json!({}),
        ambient: false,
    }))
}

fn delivered(items: &[Seq], text: &str) -> NewEvent {
    let d =
        InboxDelivered { items: items.to_vec(), now: FakeClock::START, more: 0, text: text.into() };
    NewEvent::new(EventKind::InboxDelivered(d))
}

#[test]
fn the_inbox_page_is_newest_first_and_the_summary_counts_from_a_time_on() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pm.db");
    assert_eq!(inbox_page(&path, None, 10).unwrap(), InboxPage::default());
    assert_eq!(inbox_summary(&path, FakeClock::START).unwrap(), InboxSummary::default());
    let clock = Arc::new(FakeClock::default());
    let mut log = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
    // Received a day before the summary's start: in the page, not the 24 h.
    let old = log.append(from("cli", "old")).unwrap();
    log.append(delivered(&[old], "<envelope>old</envelope>")).unwrap();
    clock.advance(Duration::from_hours(25));
    let since = crate::Timestamp(clock.now().as_millis() - 3_600_000);
    let a = log.append(from("slack:C1/1.0", "a")).unwrap();
    let b = log.append(from("timer", "b")).unwrap();
    log.append(delivered(&[a, b], "<envelope>a b</envelope>")).unwrap();
    let spam = log.append(from("slack:C2/2.0", "c")).unwrap();
    let wake = WakeDecided { item: spam, verdict: WakeVerdict::Drop, reason: "spam".into() };
    log.append(NewEvent::new(EventKind::WakeDecided(wake))).unwrap();
    let later = log.append(from("timer", "d")).unwrap();
    let wake = WakeDecided { item: later, verdict: WakeVerdict::Defer, reason: "later".into() };
    log.append(NewEvent::new(EventKind::WakeDecided(wake))).unwrap();
    let e = log.append(from("cli", "e")).unwrap();
    let mut replica = Replica::create(&path, 1, clock.clone()).unwrap();
    replica.accept("pm", &batch(&log, &After::start(), 1 << 20).unwrap()).unwrap();

    let page = inbox_page(&path, None, 3).unwrap();
    let got: Vec<_> = page.items.iter().map(|r| (r.seq, r.status.as_str())).collect();
    assert_eq!(got, [(e, "pending"), (later, "deferred"), (spam, "dropped")]);
    assert_eq!((page.total, page.older), (6, true));
    let back = inbox_page(&path, Some(spam), 10).unwrap();
    let got: Vec<_> = back.items.iter().map(|r| (r.seq, r.item.body.as_str())).collect();
    assert_eq!(got, [(b, "b"), (a, "a"), (old, "old")]);
    assert!(!back.older, "the first item is on the page");
    assert!(!inbox_page(&path, Some(a), 1).unwrap().older, "a full page, nothing older");

    let sum = inbox_summary(&path, since).unwrap();
    assert_eq!((sum.waiting, sum.deferred, sum.received, sum.dropped), (2, 1, 5, 1));
    let families: Vec<_> = sum.families.iter().map(|(f, n)| (f.as_str(), *n)).collect();
    assert_eq!(families, [("slack", 2), ("timer", 2), ("cli", 1)], "most first, then by name");
    let last = sum.last.unwrap();
    assert_eq!((last.items, last.text.as_str()), (vec![a, b], "<envelope>a b</envelope>"));
}
