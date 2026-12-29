//! The Model page's reads against a real store and `fleet.db`.

use serde_json::json;

use super::*;
use crate::children::ChildPath;
use crate::context::tests::{Fx, def_text, parse};
use crate::fleet::dashboard::fixture::{call, fleet_db};
use crate::fleet::{Actor, AgentName, supervision};
use crate::log::payloads::{
    EffectPolicy, Outcome, Response, StepCompleted, StepKind, StepOutput, StepStarted, StopReason,
    Usage,
};
use crate::log::{EventKind, NewEvent, StepLink};

const DAY: i64 = 24 * 60 * 60 * 1000;

fn subject(path: &str) -> Subject {
    Subject::of(ChildPath::parse(path).unwrap())
}

/// Appends a model step that stopped at `max_tokens` to `fx`'s log.
fn cut(fx: &mut Fx) {
    let started = StepStarted {
        kind: StepKind::Model,
        input: json!({}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    let start = NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This);
    let id = fx.store.append(start).unwrap();
    let output = StepOutput::Model(Response {
        id: "msg_cut".into(),
        content: json!([{"type": "text", "text": "cut"}]),
        stop_reason: StopReason::MaxTokens,
        usage: Usage::default(),
        upstream: None,
    });
    let done = StepCompleted { outcome: Outcome::Ok, output, duration_ms: 1, verified: false };
    fx.store.append(NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(id))).unwrap();
}

#[test]
fn the_cuts_at_max_tokens_of_the_last_day_are_visible() {
    let mut fx = Fx::new();
    cut(&mut fx);
    cut(&mut fx);
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    let now = Timestamp(crate::FakeClock::START.as_millis() + 1000);
    let v = model_view(&fx.store, db.db(), &subject("pm"), &fx.def, now).unwrap();
    assert_eq!(v.cuts, 2, "both cuts are in the last 24 h");
    let later = Timestamp(now.0 + 2 * DAY);
    let v = model_view(&fx.store, db.db(), &subject("pm"), &fx.def, later).unwrap();
    assert_eq!(v.cuts, 0, "a cut older than the day is not counted");
}

#[test]
fn the_view_is_the_prefix_the_definition_and_the_subtrees_calls_of_the_last_day() {
    let fx = Fx::new();
    let dir = tempfile::tempdir().unwrap();
    let mut db = fleet_db(dir.path());
    let now = Timestamp(10 * DAY);
    call(&db, "pm", now.0 - 1000, 7, "anthropic", 2000);
    call(&db, "pm", now.0 - 500, 9, "bedrock", 3000);
    call(&db, "pm/lead", now.0 - 400, 3, "anthropic", 500);
    call(&db, "pm/sub-4", now.0 - 300, 2, "anthropic", 100);
    call(&db, "pmx", now.0 - 300, 2, "anthropic", 10_000);
    call(&db, "pm", now.0 - 2 * DAY, 1, "old", 99_999);
    let text = def_text("[limits]\ndaily_cost = \"0.01\"\n").replace("\"m\"", "\"m2\"");
    let def = parse(&format!("thinking = {{ type = \"enabled\", budget_tokens = 1024 }}\n{text}"));
    let v = model_view(&fx.store, db.db(), &subject("pm"), &def, now).unwrap();
    assert_eq!(v.prefix_model.as_deref(), Some("m"));
    assert_eq!(
        (v.model.as_str(), v.thinking.clone()),
        ("m2", Some(json!({"type": "enabled", "budget_tokens": 1024})))
    );
    assert!(v.next_compaction());
    assert_eq!(v.upstreams, ["anthropic", "bedrock"]);
    let paths: Vec<&str> = v.usage.iter().map(|u| u.path.as_str()).collect();
    assert_eq!(paths, ["pm", "pm/lead", "pm/sub-4"]);
    assert_eq!((v.usage[0].usage.calls, v.usage[0].usage.cost_micros), (2, 5000));
    assert_eq!((v.total.calls, v.total.cost_micros, v.children_cost()), (4, 5600, 600));
    assert_eq!(v.budget.cost_micros, 5600);
    assert_eq!(v.budget.share, Some(0.56));
    assert_eq!((v.budget.hold.as_deref(), v.budget.fleet_cost_micros), (None, 15_600));
    let steps: Vec<u64> = v.calls.iter().map(|c| c.step_id.get()).collect();
    assert_eq!(steps, [9, 7, 1], "the subject's own calls, newest first");
    assert_eq!((v.calls[0].status, v.calls[0].duration_ms), (Some(200), Some(900)));
    let pm = AgentName::parse("pm").unwrap();
    crate::fleet::definitions::add(&mut db, pm.clone(), &def_text(""), "t", "").unwrap();
    supervision::hold(&mut db, &pm, &Actor::Operator, "budget: over").unwrap();
    let v = model_view(&fx.store, db.db(), &subject("pm"), &def, now).unwrap();
    assert_eq!(v.budget.hold.as_deref(), Some("budget: over"));
}

#[test]
fn a_child_has_its_own_paths_calls_and_a_zero_row_without_any() {
    let fx = Fx::new();
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    call(&db, "pm", 5, 1, "anthropic", 2000);
    let v = model_view(&fx.store, db.db(), &subject("pm/lead"), &fx.def, Timestamp(10)).unwrap();
    assert_eq!(v.usage.len(), 1);
    assert_eq!((v.usage[0].path.as_str(), v.usage[0].usage.calls), ("pm/lead", 0));
    assert!(v.calls.is_empty() && !v.next_compaction());
    assert_eq!(v.budget.share, None);
}
