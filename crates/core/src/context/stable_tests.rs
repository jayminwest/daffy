//! Byte stability of `build` across restarts, binaries and definition
//! changes (`core/context.md`, invariants 1, 4, 8 and 9).

use serde_json::{Value as Json, json};

use super::tests::{Fx, def_text, parse, registry, round, text};
use super::{EMPTY_HANDOFF, EMPTY_STATE, GENERATED_HANDOFF, build, build_with};
use crate::compaction::{self, Direct};
use crate::log::payloads::{
    EffectPolicy, InboxDelivered, ModelId, ModelInput, Outcome, StepKind, StepStarted,
};
use crate::log::{EventKind, NewEvent, StepLink, Store};
use crate::provider::{Role, serialize};
use crate::{Clock, Hash};

#[test]
fn the_frozen_texts_do_not_change() {
    // These texts are in the bytes of stored contexts (invariant 1). A
    // change here changes old requests: it needs a compaction of every agent.
    assert_eq!(EMPTY_STATE, "(state.md is empty)");
    assert_eq!(EMPTY_HANDOFF, "(no handoff: this is the first context of this agent)");
    assert_eq!(
        GENERATED_HANDOFF,
        "Handoff from the last compaction (generated text, not a source of facts):"
    );
}

#[test]
fn the_handoff_carries_the_generated_label() {
    let mut fx = Fx::new();
    let p = compaction::prefix(&fx.def, "sha256:000000000000", &registry(&fx.def), None);
    let handoff = "was fixing the build; next run the tests".to_owned();
    let direct = Direct::Emergency { handoff: handoff.clone() };
    compaction::run_direct(&mut fx.store, direct, p, &mut std::io::sink()).unwrap();
    assert_eq!(fx.request().system.handoff(), format!("{GENERATED_HANDOFF}\n\n{handoff}"));
}

#[test]
fn an_in_flight_model_step_rebuilds_its_request_after_a_kill() {
    // M2 done-when 3: the request of a model step that was in flight when
    // agentd died hashes, after the restart, to its stored request_hash.
    let mut fx = Fx::new();
    let p = compaction::prefix(&fx.def, "sha256:000000000000", &registry(&fx.def), None);
    let direct = Direct::Emergency { handoff: "h".into() };
    compaction::run_direct(&mut fx.store, direct, p, &mut std::io::sink()).unwrap();
    for n in 0..5 {
        round(&mut fx, n);
    }
    let head = fx.store.head().unwrap();
    let now = fx.clock.now();
    let delivered =
        InboxDelivered { items: vec![], now, more: 0, text: "<inbox>wake</inbox>".into() };
    let req = build_with(
        &fx.store,
        head,
        fx.def.max_tokens,
        vec![EventKind::InboxDelivered(delivered.clone())],
    )
    .unwrap();
    let bytes = serialize(&req, &fx.def.provider);
    let input = ModelInput {
        model: ModelId(req.model.clone()),
        reasoning: None,
        request_hash: Hash::of(&bytes),
        bytes: bytes.len() as u64,
    };
    let started = StepStarted {
        kind: StepKind::Model,
        input: serde_json::to_value(&input).unwrap(),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    fx.store
        .transaction(|tx| {
            tx.append(NewEvent::new(EventKind::InboxDelivered(delivered.clone())))?;
            tx.append(NewEvent::new(EventKind::StepStarted(started.clone())).step(StepLink::This))
        })
        .unwrap();
    // The kill: drop the store with the step in flight, open the DB again.
    let path = fx.store.path().to_path_buf();
    drop(std::mem::replace(&mut fx.store, Store::open(&path, fx.clock.clone()).unwrap()));
    let rebuilt = build(&fx.store, fx.store.head().unwrap(), fx.def.max_tokens).unwrap();
    assert_eq!(Hash::of(&serialize(&rebuilt, &fx.def.provider)), input.request_hash);
}

#[test]
fn model_thinking_and_ttl_come_from_the_prefix_not_the_definition() {
    // Invariant 9; only max_tokens follows the current definition.
    let mut fx = Fx::new();
    let before = fx.request();
    let changed = def_text("").replace(
        "model = \"m\"\n",
        "model = \"other\"\nmax_tokens = 999\ncache_ttl = \"5m\"\n\
         thinking = {type = \"enabled\", budget_tokens = 2000}\n",
    );
    fx.def = parse(&changed);
    let after = fx.request();
    assert_eq!(after.model, "m");
    assert_eq!(after.thinking, before.thinking);
    assert_eq!(after.cache_ttl.as_str(), "1h");
    assert_eq!(after.max_tokens, 999);
}

#[test]
fn every_tool_use_has_its_result_in_the_next_user_message() {
    // Invariant 4, over parallel calls and an envelope at the same boundary.
    let mut fx = Fx::new();
    fx.envelope("start");
    for n in 0..10 {
        let ids: Vec<String> = (0..=n % 3).map(|k| format!("toolu_{n}_{k}")).collect();
        let content: Vec<Json> = ids
            .iter()
            .map(|id| json!({"type": "tool_use", "id": id, "name": "echo", "input": {}}))
            .collect();
        let m = fx.model(Outcome::Ok, Json::Array(content));
        if n % 2 == 0 {
            fx.envelope(&format!("item {n}"));
        }
        for id in &ids {
            fx.tool(m, id, Outcome::Ok, text("ok"));
        }
    }
    let messages = fx.request().messages;
    for (i, m) in messages.iter().enumerate() {
        if m.role != Role::Assistant {
            continue;
        }
        let uses: Vec<&Json> = m.content.iter().map(|b| &b["id"]).collect();
        let next = &messages[i + 1];
        assert_eq!(next.role, Role::User);
        let results: Vec<&Json> = next
            .content
            .iter()
            .filter(|b| b["type"] == "tool_result")
            .map(|b| &b["tool_use_id"])
            .collect();
        assert_eq!(results, uses, "message {i}");
    }
}
