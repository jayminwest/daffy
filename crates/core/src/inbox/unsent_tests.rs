//! `core/inbox.md`, "Unsent replies": a turn that answers a channel item
//! with text and no `send` to its source gives one `unsent_reply` alert.

use std::sync::Arc;

use serde_json::{Value, json};

use super::unsent_reply;
use crate::log::payloads::{
    AlertCode, AlertRaised, EffectPolicy, HookPoint, HookVerdict, InboxDelivered, InboxItem,
    Outcome, OutputBody, Response, StepCompleted, StepKind, StepOutput, StepStarted, StopReason,
    ToolCall, ToolOutput, Usage, Verdict,
};
use crate::log::{EventKind, NewEvent, Source, StepLink, Store};
use crate::{FakeClock, Seq, Timestamp};

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::new(Timestamp(1_000)));
    let store = Store::create(&dir.path().join("agent.db"), "pm", clock).unwrap();
    (dir, store)
}

/// An item from `source`, delivered in its own envelope.
fn delivered(store: &mut Store, source: &str, ambient: bool) -> Seq {
    let item = InboxItem {
        source: Source::new(source),
        sender: Some("U1 (Jay)".into()),
        sent_at: Timestamp(0),
        dedupe_key: format!("k{}", store.last_seq().unwrap()),
        body: "are you there?".into(),
        meta: json!({}),
        ambient,
    };
    let seq = store
        .append(NewEvent::new(EventKind::InboxReceived(item)).source(Source::new(source)))
        .unwrap();
    let d = InboxDelivered { items: vec![seq], now: Timestamp(0), more: 0, text: "x".into() };
    store.append(NewEvent::new(EventKind::InboxDelivered(d))).unwrap();
    seq
}

/// A model step whose response is `content`; its step id.
fn model(store: &mut Store, content: Value) -> Seq {
    let started = StepStarted {
        kind: StepKind::Model,
        input: json!({}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    let id =
        store.append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This)).unwrap();
    let tools = content.as_array().is_some_and(|l| l.iter().any(|b| b["type"] == "tool_use"));
    let stop_reason = if tools { StopReason::ToolUse } else { StopReason::EndTurn };
    let usage = Usage::default();
    let r = Response { id: "m".into(), content, stop_reason, usage, upstream: None };
    let done = StepCompleted {
        outcome: Outcome::Ok,
        output: StepOutput::Model(r),
        duration_ms: 1,
        verified: false,
    };
    store.append(NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(id))).unwrap();
    id
}

/// A turn-ending text response.
fn says(store: &mut Store, text: &str) -> Seq {
    model(store, json!([{"type": "text", "text": text}]))
}

/// A model step that calls `send` to `to`, then the `send` step with
/// `outcome` and `output`.
fn sends(store: &mut Store, to: &str, outcome: Outcome, output: &str) {
    let input = json!({"to": to, "text": "hi"});
    let call = json!([{"type": "tool_use", "id": "t1", "name": "send", "input": input.clone()}]);
    let model_step = model(store, call);
    let started = StepStarted {
        kind: StepKind::Tool {
            name: "send".into(),
            call: ToolCall { model_step, tool_use_id: "t1".into() },
        },
        input,
        policy: EffectPolicy::Verify,
        attempt: 1,
    };
    let id =
        store.append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This)).unwrap();
    let body = OutputBody::Text { text: output.into() };
    let out = ToolOutput { body, is_error: outcome != Outcome::Ok, view: None, blocked_by: None };
    let output = StepOutput::Tool(out);
    let done = StepCompleted { outcome, output, duration_ms: 1, verified: false };
    store.append(NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(id))).unwrap();
}

fn alert(store: &Store) -> Option<AlertRaised> {
    unsent_reply(store).unwrap()
}

#[test]
fn a_slack_item_answered_with_text_only_gives_the_alert_with_the_text() {
    let (_dir, mut store) = store();
    delivered(&mut store, "slack:C0123/1712.33", false);
    let step = says(&mut store, "I'm here.\nWhat do you need?");
    let a = alert(&store).unwrap();
    assert_eq!(a.code, AlertCode::UnsentReply);
    assert_eq!(
        a.text,
        format!(
            "step {step} ended its turn with text and no send to slack:C0123/1712.33. Only send \
             reaches a channel, so no one saw: \"I'm here. What do you need?\". To reply, send \
             to the source."
        )
    );
}

#[test]
fn an_ok_send_to_the_conversation_or_its_resolved_operator_answers_the_item() {
    let (_dir, mut store) = store();
    delivered(&mut store, "slack:C0123/1712.33", false);
    sends(&mut store, "slack:C0123", Outcome::Ok, "sent to slack:C0123 as p1");
    says(&mut store, "posted");
    assert_eq!(alert(&store), None, "a top-level post in its conversation");
    delivered(&mut store, "slack:@U1", false);
    sends(&mut store, "operator", Outcome::Ok, "sent to slack:@U1 as p2");
    says(&mut store, "told you");
    assert_eq!(alert(&store), None, "operator resolved to the source");
}

#[test]
fn a_send_that_failed_or_went_elsewhere_does_not_answer_it() {
    let (_dir, mut store) = store();
    delivered(&mut store, "slack:#daffy", false);
    sends(&mut store, "slack:#daffy", Outcome::Error, "channel slack is down");
    sends(&mut store, "slack:#other", Outcome::Ok, "sent to slack:#other as p1");
    says(&mut store, "done");
    assert!(alert(&store).unwrap().text.contains("no send to slack:#daffy."));
}

#[test]
fn no_alert_for_cli_timer_ambient_items_or_a_turn_with_no_text() {
    let (_dir, mut store) = store();
    delivered(&mut store, "cli", false);
    delivered(&mut store, "timer", false);
    delivered(&mut store, "subagent:lead", false);
    says(&mut store, "done");
    assert_eq!(alert(&store), None, "cli, timer and subagent need no send");
    delivered(&mut store, "slack:#daffy", true);
    says(&mut store, "not for me");
    assert_eq!(alert(&store), None, "ambient");
    delivered(&mut store, "slack:#daffy", false);
    model(&mut store, json!([{"type": "text", "text": "  "}]));
    assert_eq!(alert(&store), None, "no text");
}

#[test]
fn the_alert_is_raised_once_per_turn_and_the_next_turn_starts_clean() {
    let (_dir, mut store) = store();
    delivered(&mut store, "dashboard", false);
    says(&mut store, "hello");
    let a = alert(&store).unwrap();
    store.transaction(|tx| tx.raise(&a)).unwrap();
    assert_eq!(alert(&store), None, "raised: a restart does not raise it again");
    // The next turn: its envelope holds the alert's system item and a
    // `parent` item, answered.
    delivered(&mut store, "parent", false);
    sends(&mut store, "parent", Outcome::Ok, "sent to parent as 9");
    says(&mut store, "reported");
    assert_eq!(alert(&store), None);
}

#[test]
fn an_on_idle_continue_keeps_the_turn_and_its_items() {
    let (_dir, mut store) = store();
    delivered(&mut store, "agent:pm", false);
    says(&mut store, "first");
    let v = HookVerdict {
        point: HookPoint::OnIdle,
        hook: "h".into(),
        verdict: Verdict::Continue,
        reason: "go on".into(),
        error: None,
        duration_ms: 1,
        replaced_hash: None,
        js: None,
    };
    store.append(NewEvent::new(EventKind::HookVerdict(v))).unwrap();
    delivered(&mut store, "system", false);
    says(&mut store, "second");
    assert!(alert(&store).unwrap().text.contains("no send to agent:pm."));
}

#[test]
fn a_long_text_is_quoted_on_one_line_and_cut_at_200_chars() {
    let a = AlertRaised::unsent_reply(Seq(7), &["slack:#d".into()], &"word ".repeat(100));
    let quote = a.text.split('"').nth(1).unwrap();
    assert_eq!(quote.chars().count(), 203, "{quote}");
    assert!(quote.ends_with("...") && !quote.contains('\n'));
}
