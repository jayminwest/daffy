//! The Slack tests: which item each follows, what the operator is told to post.

use std::cell::RefCell;

use serde_json::{Value, json};

use super::super::{Check, Ctx, write};
use super::{Fake, env, log_data, nop, opts, status};

fn apps() -> Fake {
    Fake::default().on(
        "fleet",
        "slack status",
        &[env(
            json!({"apps": [{"agent": "agent-1", "bot_user_id": "B1"}, {"agent": "agent-2", "bot_user_id": "B2"}]}),
        )],
    )
}

fn item(seq: u64, source: &str, sender: &str, key: &str) -> Value {
    json!({"seq": seq, "kind": "inbox_received", "payload": {"source": source, "sender": sender, "dedupe_key": key, "body": "N1 please"}})
}

fn send(seq: u64, to: &str) -> [Value; 2] {
    [
        json!({"seq": seq, "kind": "step_started", "step_id": seq, "payload": {"kind": {"type": "tool", "name": "send"}, "input": {"to": to, "text": "N1"}}}),
        json!({"seq": seq + 1, "kind": "step_completed", "step_id": seq, "payload": {"outcome": "ok", "output": {"type": "tool"}}}),
    ]
}

fn log(events: &[Value]) -> super::Output {
    env(json!({ "events": events }))
}

/// Runs `test` on `fake` with a Slack conversation; its result and what it said.
fn run(fake: &Fake, test: fn(&Ctx) -> Check) -> (Check, String) {
    let mut o = opts();
    o.slack_channel = Some("C1".into());
    let said = RefCell::new(String::new());
    let say = |s: &str| said.borrow_mut().push_str(s);
    let c = Ctx { shell: fake, opts: &o, nonce: "N1".into(), pause: &nop, say: &say };
    let got = test(&c);
    (got, said.into_inner())
}

#[test]
fn slack_mention_follows_the_item_to_its_reply() {
    let fake = apps().on("agent-1", "daffy --json status", &[status(9, None)]).on(
        "agent-1",
        "log --since 9",
        &[env(log_data())],
    );
    let (got, said) = run(&fake, write::slack_mention);
    assert_eq!(
        got.unwrap(),
        "agent-1: one item from slack:C1/100.1; its send to that source is ok"
    );
    assert!(said.contains("type @agent-1 (a real mention, <@B1>) then: N1: reply"), "{said}");
}

#[test]
fn slack_mention_takes_a_reposted_message_but_not_one_message_twice() {
    let op = "U9 (operator)";
    let mut events = vec![
        item(10, "slack:C1/100.1", op, "C1:100.1"),
        item(11, "slack:C1/200.1", op, "C1:200.1"),
    ];
    events.extend(send(12, "slack:C1/100.1"));
    let fake = apps().on("agent-1", "daffy --json status", &[status(9, None)]).on(
        "agent-1",
        "log --since 9",
        &[log(&events)],
    );
    assert!(run(&fake, write::slack_mention).0.is_ok());
    events.push(item(14, "slack:C1/100.1", op, "C1:100.1"));
    let fake = apps().on("agent-1", "daffy --json status", &[status(9, None)]).on(
        "agent-1",
        "log --since 9",
        &[log(&events)],
    );
    let f = run(&fake, write::slack_mention).0.unwrap_err();
    assert_eq!(f.detail, "agent-1 has 2 items for one Slack message (C1:100.1)");
}

#[test]
fn slack_agents_follows_agent_1s_mention_past_the_operators_post() {
    let (op, a, b) = ("U9 (operator)", "B1 (agent-1)", "B2 (agent-2)");
    let log_a =
        vec![item(10, "slack:C1/100.1", op, "C1:100.1"), item(11, "slack:C1/100.1", b, "C1:100.3")];
    // The operator's post reached agent-2 first; agent-1's mention came after.
    let mut log_b =
        vec![item(20, "slack:C1/100.1", op, "C1:100.1"), item(21, "slack:C1/100.1", a, "C1:100.2")];
    log_b.extend(send(22, "slack:C1/100.1"));
    let fake = apps()
        .on("agent-1", "daffy --json status", &[status(9, None)])
        .on("agent-2", "daffy --json status", &[status(19, None)])
        .on("agent-1", "log --since 9", &[log(&log_a)])
        .on("agent-2", "log --since 19", &[log(&log_b)]);
    let (got, said) = run(&fake, write::slack_agents);
    assert_eq!(
        got.unwrap(),
        "agent-2 got agent-1's mention from B1 (agent-1) (slack:C1/100.1); agent-2's reply reached agent-1 in thread 100.1"
    );
    assert!(said.contains("type @agent-1 (a real mention, <@B1>) then: N1:"), "{said}");
    assert!(said.contains("mention agent-2 (Slack user B2)") && !said.contains("<@B2>"), "{said}");
}

#[test]
fn slack_agents_waits_for_agent_1s_mention_not_the_operators() {
    let op = "U9 (operator)";
    let only_op = || log(&[item(10, "slack:C1/100.1", op, "C1:100.1")]);
    let fake = apps().on("agent-", "daffy --json status", &[status(9, None)]).on(
        "agent-",
        "log --since 9",
        &[only_op()],
    );
    let f = run(&fake, write::slack_agents).0.unwrap_err();
    assert_eq!(f.detail, "agent-2: no item from B1 (agent-1) within 9s");
}
