//! `core/children.md`, "Subsession": the seed of a `fork` is the parent's
//! last request, byte for byte, then the role block (done-when 2); a
//! `fresh` seed is the parent's tools array with an identity, empty state
//! and handoff.

use serde_json::json;

use super::*;
use crate::Seq;
use crate::compaction;
use crate::context::tests::{Fx, round, text, tool_use};
use crate::context::{EMPTY_HANDOFF, EMPTY_STATE};
use crate::definition::Reasoning;
use crate::log::EventKind;
use crate::log::payloads::{Outcome, StepKind};
use crate::provider::{Message, Role, serialize};

/// A parent that has run one round and then called a spawn: the request of
/// that model step, and the spawn's tool step.
fn spawned() -> (Fx, Vec<u8>, Seq) {
    let mut fx = Fx::new();
    fx.envelope("plan M7");
    round(&mut fx, 1);
    let last = fx.bytes();
    let m = fx.model(Outcome::Ok, tool_use("toolu_spawn"));
    fx.tool(m, "toolu_spawn", Outcome::Ok, text("started"));
    let events = fx.store.read(Seq(1)..).unwrap();
    let spawn = events
        .iter()
        .rev()
        .find(|e| matches!(&e.kind, EventKind::StepStarted(s) if matches!(s.kind, StepKind::Tool { .. })))
        .unwrap()
        .seq;
    (fx, last, spawn)
}

fn spawn(step_id: Seq, context: ChildContext) -> Spawn<'static> {
    Spawn {
        parent: "pm",
        step_id,
        task: "review the diff",
        context,
        model: "cheap",
        reasoning: None,
    }
}

fn role_text(m: &Message) -> &str {
    assert_eq!(m.role, Role::User);
    m.content[0]["text"].as_str().unwrap()
}

#[test]
fn a_fork_seed_is_the_parents_last_request_then_the_role_block() {
    let (fx, last, step_id) = spawned();
    let s = spawn(step_id, ChildContext::Fork);
    let seed = seed(&fx.store, &fx.def, &s, None).unwrap().0;
    let mut req = seed.request(fx.def.max_tokens).unwrap();
    let role = req.messages.pop().unwrap();
    assert_eq!(serialize(&req, &fx.def.provider), last, "the prefix is the parent's request");
    assert_eq!(role_text(&role), role_block(&s, fx.def.children.result_max));
    assert_eq!(seed.model, fx.def.model, "a fork keeps the parent's model");
}

#[test]
fn a_fresh_seed_has_the_parents_tools_and_no_history() {
    let (fx, _, step_id) = spawned();
    let s = spawn(step_id, ChildContext::Fresh);
    let seed = seed(&fx.store, &fx.def, &s, None).unwrap().0;
    let parent = fx.request();
    assert_eq!(seed.tools, parent.tools.get(), "the tools array, byte for byte");
    assert_eq!(seed.identity, compaction::identity(&fx.def, None));
    assert_eq!((seed.state.as_str(), seed.handoff.as_str()), (EMPTY_STATE, EMPTY_HANDOFF));
    assert_eq!(seed.model, "cheap");
    assert_eq!(seed.messages.len(), 1);
    assert_eq!(role_text(&seed.messages[0]), role_block(&s, fx.def.children.result_max));
}

#[test]
fn a_fresh_seed_carries_the_spawns_reasoning_level_and_a_fork_the_parents() {
    let (fx, _, step_id) = spawned();
    let mut s = spawn(step_id, ChildContext::Fresh);
    s.reasoning = Some(Reasoning::Max);
    let fresh = seed(&fx.store, &fx.def, &s, None).unwrap().0;
    assert_eq!(fresh.reasoning, Some(Reasoning::Max));
    assert_eq!(fresh.request(fx.def.max_tokens).unwrap().reasoning, Some(Reasoning::Max));
    assert_eq!(fresh.prefix().reasoning, Some(Reasoning::Max));
    assert_eq!(Seed::from_blob(&fresh.blob()).unwrap().reasoning, Some(Reasoning::Max));
    // A fork takes its level from the parent's prefix, which has none here.
    let forked = seed(&fx.store, &fx.def, &spawn(step_id, ChildContext::Fork), None).unwrap().0;
    assert_eq!(forked.reasoning, None);
}

#[test]
fn the_role_block_names_the_task_the_parent_and_the_result_cap() {
    let s = spawn(Seq(31), ChildContext::Fork);
    assert_eq!(
        role_block(&s, 4000),
        "You are subsession 31 of pm. Your only task: review the diff. You are not pm. End your \
         turn when the task is done: your last message is your result. Your parent reads at \
         most 4000 tokens of it: put details in files and name them."
    );
}

#[test]
fn a_seed_round_trips_through_its_blob() {
    let (fx, _, step_id) = spawned();
    let seed = seed(&fx.store, &fx.def, &spawn(step_id, ChildContext::Fork), None).unwrap().0;
    assert_eq!(Seed::from_blob(&seed.blob()).unwrap(), seed);
    assert_eq!(Seed::from_blob(b"{}").unwrap_err().code(), "db_corrupt");
    let mut bad = seed;
    bad.cache_ttl = "2h".into();
    let err = bad.request(100).unwrap_err();
    assert!(err.to_string().contains("not 5m or 1h"), "{err}");
    bad.cache_ttl = "5m".into();
    bad.tools = "not json".into();
    assert_eq!(bad.request(100).unwrap_err().code(), "db_corrupt");
}

#[test]
fn a_step_that_is_not_a_spawn_has_no_seed() {
    let (mut fx, _, _) = spawned();
    let m = fx.model(Outcome::Ok, json!([{"type": "text", "text": "done"}]));
    for (step_id, problem) in [(m, "it is a model step"), (Seq(9999), "it has no step_started")] {
        let err = seed(&fx.store, &fx.def, &spawn(step_id, ChildContext::Fork), None).unwrap_err();
        assert_eq!(err.code(), "not_found");
        assert!(err.to_string().contains(problem), "{err}");
    }
}
