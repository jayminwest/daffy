//! The protocol on the wire, the pause state from the log, and the chat view.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::log::payloads::{
    AgentPaused, AgentResumed, CompactionCompleted, EffectPolicy, InboxItem, ModelId, Outcome,
    OutputBody, Prefix, StepCompleted, StepKind, StepOutput, StepStarted, ToolCall, ToolOutput,
};
use crate::log::{NewEvent, StepLink};
use crate::{Clock, FakeClock, Hash};

fn store() -> (tempfile::TempDir, Store, Arc<FakeClock>) {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::new(Timestamp(1_000)));
    let store = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
    (dir, store, clock)
}

#[test]
fn requests_are_tagged_by_op_with_defaults() {
    let r: Request = serde_json::from_str(r#"{"op":"follow"}"#).unwrap();
    assert_eq!(r, Request::Follow { since: Seq(0), kinds: None, wait: true });
    let r: Request = serde_json::from_str(r#"{"op":"resume"}"#).unwrap();
    assert_eq!((r.op(), r), ("resume", Request::Resume {}));
    let r: Request = serde_json::from_str(r#"{"op":"pause"}"#).unwrap();
    assert_eq!(r, Request::Pause { reason: String::new() });
    let r = Request::Send { id: "u1".into(), text: "hi".into() };
    let v = serde_json::to_value(&r).unwrap();
    assert_eq!(v, json!({"op": "send", "id": "u1", "text": "hi"}));
    // A purge says what and why: both fields are required.
    assert!(serde_json::from_str::<Request>(r#"{"op":"purge"}"#).is_err());
    assert!(serde_json::from_str::<Request>(r#"{"op":"purge","match":"k"}"#).is_err());
    let r: Request = serde_json::from_str(r#"{"op":"purge","match":"k","reason":"r"}"#).unwrap();
    assert_eq!((r.op(), r), ("purge", Request::Purge { needle: "k".into(), reason: "r".into() }));
    let ops = [
        Request::Status {},
        Request::Compact { emergency: true, reason: String::new() },
        Request::Follow { since: Seq(3), kinds: Some(vec!["inbox_received".into()]), wait: false },
    ];
    for r in ops {
        let back: Request = serde_json::from_value(serde_json::to_value(&r).unwrap()).unwrap();
        assert_eq!(back, r);
    }
}

#[test]
fn an_error_answer_is_found_by_its_error_field() {
    let body = ErrorBody::new("conflict", "not paused", Some("run 'daffy pause'".into()));
    let v = serde_json::to_value(&body).unwrap();
    assert_eq!(ErrorBody::of(&v), Some(body));
    assert_eq!(ErrorBody::of(&json!({"seq": 4})), None);
    let bare = serde_json::to_value(ErrorBody::new("invalid", "x", None)).unwrap();
    assert!(bare.get("hint").is_none());
}

#[test]
fn unknown_kinds_name_the_valid_ones() {
    check_kinds(&["inbox_received".into(), "step_started".into()]).unwrap();
    let e = check_kinds(&["inbox".into()]).unwrap_err();
    assert_eq!((e.code.as_str(), e.error.as_str()), ("invalid", "unknown event kind \"inbox\""));
    assert!(e.hint.unwrap().contains("agent_paused"));
}

#[test]
fn the_last_pause_or_resume_decides_paused() {
    let (_dir, mut store, clock) = store();
    assert_eq!(paused(&store).unwrap(), None);
    let pause = |reason: &str| {
        NewEvent::new(EventKind::AgentPaused(AgentPaused {
            by: PauseBy::Operator,
            reason: reason.into(),
        }))
    };
    let seq = store.append(pause("testing")).unwrap();
    let got = paused(&store).unwrap().unwrap();
    assert_eq!(
        got,
        Paused { by: PauseBy::Operator, reason: "testing".into(), since: clock.now(), seq }
    );
    store
        .append(NewEvent::new(EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator })))
        .unwrap();
    assert_eq!(paused(&store).unwrap(), None);
    clock.advance(Duration::from_secs(60));
    store.append(pause("again")).unwrap();
    assert_eq!(paused(&store).unwrap().unwrap().reason, "again");
}

#[test]
fn a_wire_event_round_trips_to_the_typed_event() {
    let (_dir, mut store, _) = store();
    store.append(item("u1", "hello")).unwrap();
    let e = store.read(..).unwrap().pop().unwrap();
    let wire = WireEvent::of(&e);
    let v = serde_json::to_value(&wire).unwrap();
    assert_eq!(v["kind"], "inbox_received");
    assert_eq!(v["v"], 1);
    assert_eq!(v["source"], "cli");
    assert!(v.get("step_id").is_none());
    assert_eq!(v["payload"]["body"], "hello");
    let back: WireEvent = serde_json::from_value(v).unwrap();
    assert_eq!(back.event().unwrap(), e);
    let bad = WireEvent { kind: "nope".into(), ..back };
    assert!(bad.event().is_err());
}

fn item(id: &str, body: &str) -> NewEvent {
    NewEvent::new(EventKind::InboxReceived(InboxItem {
        source: Source::new("cli"),
        sender: Some("operator".into()),
        sent_at: Timestamp(0),
        dedupe_key: id.into(),
        body: body.into(),
        meta: json!({}),
        ambient: false,
    }))
    .source(Source::new("cli"))
}

/// A `send` step: `step_started`, then `step_completed` with `outcome`.
fn send_step(store: &mut Store, input: Value, outcome: Outcome, output: &str, verified: bool) {
    let started = StepStarted {
        kind: StepKind::Tool {
            name: "send".into(),
            call: ToolCall { model_step: Seq(1), tool_use_id: "t1".into() },
        },
        input,
        policy: EffectPolicy::Verify,
        attempt: 1,
    };
    let id =
        store.append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This)).unwrap();
    let body = OutputBody::Text { text: output.into() };
    let out = ToolOutput { body, is_error: outcome != Outcome::Ok, view: None, blocked_by: None };
    let done = StepCompleted { outcome, output: StepOutput::Tool(out), duration_ms: 12, verified };
    store.append(NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(id))).unwrap();
}

fn lines(store: &Store, steps: bool) -> Vec<Line> {
    let mut chat = Chat::new(steps);
    store.read(..).unwrap().iter().flat_map(|e| chat.push(e)).collect()
}

fn texts(lines: &[Line]) -> Vec<String> {
    lines
        .iter()
        .map(|l| match l {
            Line::Sent { text, .. } => format!("you: {text}"),
            Line::Reply { text, .. } => format!("agent: {text}"),
            Line::Step { name, outcome, .. } => format!("· {name} {outcome:?}"),
        })
        .collect()
}

#[test]
fn chat_shows_cli_items_and_ok_sends_to_cli_only() {
    let (_dir, mut store, _) = store();
    store.append(item("u1", "hello")).unwrap();
    send_step(
        &mut store,
        json!({"to": "operator", "text": "hi"}),
        Outcome::Ok,
        "sent to cli as 2",
        false,
    );
    send_step(
        &mut store,
        json!({"to": "chat:#room", "text": "x"}),
        Outcome::Ok,
        "sent to chat:#room as p1",
        false,
    );
    send_step(&mut store, json!({"to": "cli", "text": "lost"}), Outcome::Error, "boom", false);
    send_step(
        &mut store,
        json!({"to": "cli", "text": "late"}),
        Outcome::Ok,
        "sent to cli as 8",
        true,
    );
    assert_eq!(texts(&lines(&store, false)), ["you: hello", "agent: hi", "agent: late"]);
    let all = texts(&lines(&store, true));
    assert_eq!(all.len(), 7, "{all:?}");
    assert_eq!(all[2], "· send Ok");
    assert_eq!(all[4], "· send Error");
}

#[test]
fn a_reply_with_its_output_in_a_blob_uses_the_input_address() {
    let (_dir, mut store, _) = store();
    send_step(&mut store, json!({"to": "cli", "text": "big"}), Outcome::Ok, "x", false);
    let mut events = store.read(..).unwrap();
    if let EventKind::StepCompleted(c) = &mut events[1].kind {
        c.output = StepOutput::Tool(ToolOutput {
            body: OutputBody::Blob { blob: Hash::of(b"x"), size: 1 },
            is_error: false,
            view: None,
            blocked_by: None,
        });
    }
    let mut chat = Chat::new(false);
    let got: Vec<Line> = events.iter().flat_map(|e| chat.push(e)).collect();
    assert_eq!(texts(&got), ["agent: big"]);
}

#[test]
fn a_completion_without_its_start_in_the_stream_shows_nothing() {
    let (_dir, mut store, _) = store();
    send_step(
        &mut store,
        json!({"to": "cli", "text": "hi"}),
        Outcome::Ok,
        "sent to cli as 1",
        false,
    );
    let events = store.read(..).unwrap();
    let mut chat = Chat::new(true);
    assert_eq!(chat.push(&events[1]), []);
}

#[test]
fn clock_is_the_local_time_of_day() {
    let zone = crate::timefmt::Zone::utc();
    assert_eq!(crate::timefmt::clock(Timestamp(14 * 3_600_000 + 2 * 60_000), &zone), "14:02");
}

#[test]
fn a_fleet_resume_clears_only_a_pause_by_fleetd() {
    let (_dir, mut store, _) = store();
    let kinds = |s: &Store| -> Vec<&'static str> {
        s.read(..).unwrap().iter().map(|e| e.kind.name()).collect()
    };
    let fleet = |s: &mut Store, op: &str, reason: &str| apply_command(s, op, "fleetd", reason);
    let first = fleet(&mut store, "pause", "kill switch: test").unwrap();
    assert_eq!(fleet(&mut store, "pause", "again").unwrap(), first, "a pause is a state");
    let p = paused(&store).unwrap().unwrap();
    assert_eq!((p.by, p.reason.as_str()), (PauseBy::Fleetd, "kill switch: test"));
    let resumed = fleet(&mut store, "resume", "").unwrap();
    assert!(resumed > first);
    assert_eq!(fleet(&mut store, "resume", "").unwrap(), resumed);
    assert_eq!(paused(&store).unwrap(), None);
    // The operator's pause stays.
    let op = EventKind::AgentPaused(AgentPaused { by: PauseBy::Operator, reason: "mine".into() });
    let mine = store.append(NewEvent::new(op)).unwrap();
    assert_eq!(fleet(&mut store, "resume", "").unwrap(), mine);
    assert_eq!(fleet(&mut store, "pause", "kill").unwrap(), mine);
    assert_eq!(fleet(&mut store, "purge", "").unwrap(), mine);
    assert_eq!(apply_command(&mut store, "resume", "someone", "").unwrap(), mine, "unknown by");
    assert_eq!(paused(&store).unwrap().unwrap().by, PauseBy::Operator);
    let n = kinds(&store).iter().filter(|k| k.starts_with("agent_")).count();
    assert_eq!(n, 3);
}

#[test]
fn an_operator_command_acts_as_daffy_pause_and_resume() {
    let (_dir, mut store, _) = store();
    let op = |s: &mut Store, op: &str, reason: &str| apply_command(s, op, "operator", reason);
    let first = op(&mut store, "pause", "dashboard:me@example.com: review").unwrap();
    assert_eq!(op(&mut store, "pause", "again").unwrap(), first, "a pause is a state");
    let p = paused(&store).unwrap().unwrap();
    assert_eq!((p.by, p.reason.as_str()), (PauseBy::Operator, "dashboard:me@example.com: review"));
    let resumed = op(&mut store, "resume", "").unwrap();
    assert!(resumed > first);
    assert_eq!(paused(&store).unwrap(), None);
    assert_eq!(op(&mut store, "resume", "").unwrap(), resumed, "not paused: nothing to do");
    // An operator's resume clears any pause, as `daffy resume`: here agentd's.
    let by_agentd = AgentPaused { by: PauseBy::Agentd, reason: "poisoned step 3".into() };
    store.append(NewEvent::new(EventKind::AgentPaused(by_agentd))).unwrap();
    let cleared = op(&mut store, "resume", "").unwrap();
    let last = store.read(..).unwrap().pop().unwrap();
    assert_eq!(last.seq, cleared);
    assert!(matches!(last.kind, EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator })));
    // `compact` appends nothing: agentd's loop runs it.
    assert_eq!(op(&mut store, "compact", "").unwrap(), cleared);
}

fn compacted(store: &mut Store) {
    let head = store.last_seq().unwrap().next();
    let prefix = Prefix {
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
    };
    let done = CompactionCompleted {
        started: head,
        new_head: head,
        prefix,
        state_version: head,
        handoff: "h".into(),
        fork_steps: 0,
        tokens: None,
    };
    store.append(NewEvent::new(EventKind::CompactionCompleted(done))).unwrap();
}

#[test]
fn purge_answers_the_seq_and_the_count_and_never_names_the_text() {
    let (_dir, mut store, _) = store();
    store.append(item("u1", "key sk-live-1")).unwrap();
    store.append(item("u2", "again sk-live-1")).unwrap();
    store.append(item("u3", "plain")).unwrap();
    let in_tail = |s: &mut Store| purge(s, "sk-live-1", "leak").unwrap_err();
    assert!(matches!(in_tail(&mut store), PurgeError::InTail), "before any compaction");
    compacted(&mut store);
    store.append(item("u4", "tail sk-live-2")).unwrap();
    let last = store.last_seq().unwrap();
    for (needle, reason, code) in [
        ("", "r", "invalid"),
        ("sk", " ", "invalid"),
        ("nowhere", "r", "not_found"),
        ("sk-live-2", "r", "conflict"),
    ] {
        let e = purge(&mut store, needle, reason).unwrap_err();
        assert_eq!(e.code(), code, "{needle:?}");
        assert!(e.hint().is_some());
        assert!(needle.is_empty() || !e.to_string().contains(needle), "{e}");
    }
    assert_eq!(store.last_seq().unwrap(), last, "a failed purge writes nothing");
    let p = purge(&mut store, "sk-live-1", "leaked key").unwrap();
    assert_eq!(p, Purged { seq: last.next(), events: 2 });
    let wire = serde_json::to_value(p).unwrap();
    assert_eq!(wire, json!({"seq": last.next(), "events": 2}));
    assert!(matches!(purge(&mut store, "sk-live-1", "r").unwrap_err(), PurgeError::Absent));
}

#[test]
fn a_match_across_json_escaping_or_in_the_schema_changes_nothing() {
    let (_dir, mut store, _) = store();
    store.append(item("u1", "line one\nsk-9 and please verify")).unwrap();
    send_step(&mut store, json!({"to": "operator", "text": "ok"}), Outcome::Ok, "sent", true);
    compacted(&mut store);
    let last = store.last_seq().unwrap();
    // `\n` + `nsk-9` in the JSON is a newline + `sk-9` in the text.
    let e = purge(&mut store, "nsk-9", "r").unwrap_err();
    assert!(matches!(e, PurgeError::Absent), "{e}");
    // A field name is not text the agent saw.
    assert!(matches!(purge(&mut store, "dedupe_key", "r").unwrap_err(), PurgeError::Absent));
    // `verify` is also the step's effect policy: the log could not read it.
    let e = purge(&mut store, "verify", "r").unwrap_err();
    assert_eq!((e.code(), e.to_string().contains("verify")), ("invalid", false), "{e}");
    assert!(e.hint().unwrap().contains("longer"), "{e:?}");
    assert_eq!(store.last_seq().unwrap(), last, "a failed purge writes nothing");
    let p = purge(&mut store, "line one\nsk-9", "leak").unwrap();
    assert_eq!(p.events, 1);
    let payloads: Vec<String> =
        store.read(..).unwrap().iter().map(|e| e.kind.to_payload().unwrap()).collect();
    assert!(payloads[0].contains(r#""body":"[purged] and please verify""#), "{}", payloads[0]);
}

#[test]
fn a_parent_cascade_resumes_only_its_own_pause() {
    let (_dir, mut store, _) = store();
    let first = apply_parent(&mut store, true, "parent pm paused: review").unwrap();
    assert_eq!(apply_parent(&mut store, true, "again").unwrap(), first, "a pause is a state");
    assert_eq!(paused(&store).unwrap().unwrap().by, PauseBy::Parent);
    let resumed = apply_parent(&mut store, false, "").unwrap();
    assert!(resumed > first);
    assert_eq!(paused(&store).unwrap(), None);
    assert_eq!(apply_parent(&mut store, false, "").unwrap(), resumed);
    // The operator's pause of the subagent stays when the parent resumes.
    let op = EventKind::AgentPaused(AgentPaused { by: PauseBy::Operator, reason: "mine".into() });
    let mine = store.append(NewEvent::new(op)).unwrap();
    assert_eq!(apply_parent(&mut store, true, "parent").unwrap(), mine);
    assert_eq!(apply_parent(&mut store, false, "").unwrap(), mine);
    assert_eq!(paused(&store).unwrap().unwrap().by, PauseBy::Operator);
}
