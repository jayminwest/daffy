//! `pm-quiz-plant` and `pm-quiz`: the facts fixture, the plant's day, and
//! the quiz's score.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::super::facts::{FACTS, day};
use super::super::{parse, quiz};
use super::{Fake, ctx, env, ok, opts};

#[test]
fn the_facts_are_twenty_with_one_rare_answer_each() {
    assert_eq!(FACTS.len(), 20);
    let mut answers: Vec<&str> = FACTS.iter().map(|f| f.answer).collect();
    answers.sort_unstable();
    answers.dedup();
    assert_eq!(answers.len(), 20);
    for (i, f) in FACTS.iter().enumerate() {
        assert!(quiz::holds(f.text, f.answer), "fact {} holds its answer", i + 1);
        assert!(
            !quiz::holds(&quiz::question_text(i + 1), f.answer),
            "question {} gives it away",
            i + 1
        );
        for (j, g) in FACTS.iter().enumerate() {
            assert!(
                i == j || !quiz::holds(g.text, f.answer),
                "fact {} holds answer {}",
                j + 1,
                i + 1
            );
        }
    }
    let days: Vec<usize> = (1..=20).map(day).collect();
    assert_eq!(days.iter().filter(|d| **d == 1).count(), 3);
    assert_eq!(days.iter().filter(|d| **d == 7).count(), 2);
    assert_eq!(days.last(), Some(&7));
}

#[test]
fn holds_ignores_case_spaces_and_punctuation() {
    assert!(quiz::holds("It's the EMBER-russet, I think.", "Ember Russet"));
    assert!(!quiz::holds("I don't remember.", "Varga"));
}

const DAY: i64 = 86_400_000;
const T0: i64 = 1_800_000_000_000;

fn plant_item(seq: u64, n: usize, ts: i64) -> Value {
    json!({"seq": seq, "ts": ts, "kind": "inbox_received", "source": "agentd",
           "payload": {"source": "cli", "sender": "operator", "body": quiz::plant_text(n)}})
}

/// Facts `1..=upto`, each planted on its day.
fn planted_log(upto: usize) -> Vec<Value> {
    (1..=upto)
        .map(|n| {
            let (seq, d) = (u64::try_from(n).unwrap(), i64::try_from(day(n)).unwrap());
            plant_item(seq * 10, n, T0 + (d - 1) * DAY)
        })
        .collect()
}

fn have(upto: usize) -> BTreeMap<usize, i64> {
    quiz::planted(&parse::events(&json!({ "events": planted_log(upto) })))
}

#[test]
fn plan_plants_the_next_day_once_a_day() {
    assert_eq!(
        quiz::plan(&BTreeMap::new(), T0),
        quiz::Plan::Plant { day: 1, facts: vec![1, 2, 3] }
    );
    let three = have(3);
    assert_eq!(three.len(), 3);
    assert_eq!(quiz::plan(&three, T0 + 3_600_000), quiz::Plan::Wait { day: 2, ago: 3_600_000 });
    assert_eq!(
        quiz::plan(&three, T0 + 20 * 3_600_000),
        quiz::Plan::Plant { day: 2, facts: vec![4, 5, 6] }
    );
    // A day begun but cut short finishes at once.
    let mut cut = have(4);
    assert_eq!(quiz::plan(&cut, T0 + DAY), quiz::Plan::Plant { day: 2, facts: vec![5, 6] });
    cut.remove(&2);
    assert_eq!(quiz::plan(&cut, T0 + DAY), quiz::Plan::Plant { day: 1, facts: vec![2] });
    assert_eq!(quiz::plan(&have(20), T0 + 7 * DAY), quiz::Plan::Done);
    assert_eq!(quiz::quiz_day(&have(20), T0 + 29 * DAY), Some(30));
    assert_eq!(quiz::quiz_day(&BTreeMap::new(), T0), None);
}

#[test]
fn planted_reads_only_cli_items_that_start_with_a_facts_words() {
    let mut log = planted_log(1);
    log.push(json!({"seq": 11, "ts": T0, "kind": "inbox_received",
                    "payload": {"source": "chat:dm/pm", "body": quiz::plant_text(2)}}));
    log.push(json!({"seq": 12, "ts": T0, "kind": "inbox_received",
                    "payload": {"source": "cli", "body": format!("see: {}", quiz::plant_text(3))}}));
    log.push(plant_item(13, 11, T0));
    let got = quiz::planted(&parse::events(&json!({ "events": log })));
    assert_eq!(got.keys().copied().collect::<Vec<_>>(), [1, 11]);
}

fn quiz_fake(upto: usize, now: i64, reply: &str) -> Fake {
    let reply = json!({"events": [
        {"seq": 51, "kind": "step_started", "step_id": 51, "payload": {"kind": {"type": "tool", "name": "send"}, "input": {"to": "cli", "text": "first"}}},
        {"seq": 52, "kind": "step_completed", "step_id": 51, "payload": {"outcome": "error"}},
        {"seq": 53, "kind": "step_started", "step_id": 53, "payload": {"kind": {"type": "tool", "name": "send"}, "input": {"to": "cli", "text": reply}}},
        {"seq": 54, "kind": "step_completed", "step_id": 53, "payload": {"outcome": "ok"}}
    ]});
    Fake::default()
        .on("pm", "date +%s", &[ok(&format!("{}\n", now / 1000))])
        .on("pm", "--kinds inbox_received", &[env(json!({ "events": planted_log(upto) }))])
        .on("pm", "--kinds step_started,step_completed", &[env(reply)])
        .on("pm", "daffy --json status", &[env(json!({"last": 50}))])
        .on("pm", "daffy --json send", &[env(json!({"seq": 60}))])
        .on("pm", "true", &[ok("")])
}

fn answers(skip: usize) -> String {
    FACTS.iter().skip(skip).map(|f| f.answer).collect::<Vec<_>>().join(" ")
}

#[test]
fn pm_quiz_wants_eighteen_of_twenty_on_day_thirty() {
    let mut o = opts();
    o.write = true;
    let fake = quiz_fake(20, T0 + 30 * DAY, &answers(2));
    let got = quiz::quiz(&ctx(&fake, &o)).unwrap();
    assert!(got.starts_with("pm: 18/20 right on day 31; missed 1 (wanted Varga, got '"), "{got}");
    assert_eq!(fake.ran("vm-live pm-quiz question"), 20);
    let fake = quiz_fake(20, T0 + 30 * DAY, &answers(3));
    let f = quiz::quiz(&ctx(&fake, &o)).unwrap_err();
    assert!(!f.skip && f.detail.starts_with("pm: 17/20 right"), "{f:?}");
    let early = quiz_fake(20, T0 + 20 * DAY, "");
    let f = quiz::quiz(&ctx(&early, &o)).unwrap_err();
    assert!(f.skip && f.detail.starts_with("day 21 of the quiz clock"), "{f:?}");
    assert_eq!(early.ran("daffy --json send"), 0);
    let short = quiz_fake(18, T0 + 30 * DAY, "");
    let f = quiz::quiz(&ctx(&short, &o)).unwrap_err();
    assert_eq!(f.detail, "pm: facts 19, 20 were never planted");
}

#[test]
fn pm_quiz_stops_at_a_question_with_no_reply() {
    let mut o = opts();
    o.write = true;
    let fake = Fake::default()
        .on("pm", "date +%s", &[ok(&format!("{}\n", (T0 + 30 * DAY) / 1000))])
        .on("pm", "--kinds inbox_received", &[env(json!({ "events": planted_log(20) }))])
        .on("pm", "--kinds step_started", &[env(json!({"events": []}))])
        .on("pm", "daffy --json status", &[env(json!({"last": 50}))])
        .on("pm", "daffy --json send", &[env(json!({"seq": 60}))])
        .on("pm", "true", &[ok("")]);
    let f = quiz::quiz(&ctx(&fake, &o)).unwrap_err();
    assert_eq!(f.detail, "pm: no reply to question 1 within 9s");
    assert_eq!(fake.ran("daffy --json send"), 1);
}

#[test]
fn pm_quiz_plant_sends_the_days_facts_one_message_each() {
    let mut o = opts();
    o.write = true;
    let fake = quiz_fake(3, T0 + DAY, "");
    assert_eq!(
        quiz::plant(&ctx(&fake, &o)).unwrap(),
        "pm: day 2: facts 4, 5, 6 planted as cli items 60, 60, 60"
    );
    assert_eq!(fake.ran("vm-live pm-quiz fact"), 3);
    assert_eq!(fake.ran(&quiz::plant_text(4).replace('\'', "'\\''")), 1);
    let again = quiz_fake(3, T0 + 3_600_000, "");
    let f = quiz::plant(&ctx(&again, &o)).unwrap_err();
    assert_eq!(f.detail, "the last plant went in 1 h ago; day 2's facts wait for the next day");
    assert!(f.skip);
    assert_eq!(again.ran("daffy --json send"), 0);
    let done = quiz_fake(20, T0 + 10 * DAY, "");
    let f = quiz::plant(&ctx(&done, &o)).unwrap_err();
    assert!(
        f.skip && f.detail == "all 20 facts are planted; today is day 11 of the quiz clock",
        "{f:?}"
    );
}
