//! Tests for `size()` (`core/context.md`, "Functions").

use serde_json::json;

use super::{build, render_tail, size};
use crate::compaction::{self, Direct};
use crate::log::payloads::{Outcome, Usage};
use crate::provider::{estimate, serialize};

use super::tests::{Fx, registry, text, tool_use};

fn usage(input: u64, read: u64, write: u64, output: u64) -> Usage {
    Usage {
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: read,
        cache_write_tokens: write,
        cost: None,
    }
}

fn size_of(fx: &Fx) -> u64 {
    size(&fx.store, fx.store.head().unwrap(), &fx.def).unwrap()
}

fn whole_request(fx: &Fx) -> u64 {
    let bytes = serialize(&fx.request(), &fx.def.provider);
    estimate(bytes.len() as u64, &fx.def.provider)
}

#[test]
fn a_new_agent_is_the_estimate_of_the_whole_request() {
    let mut fx = Fx::new();
    assert_eq!(size_of(&fx), whole_request(&fx));
    fx.envelope("hello there");
    assert_eq!(size_of(&fx), whole_request(&fx));
}

#[test]
fn the_last_model_step_gives_its_usage_with_its_output() {
    let mut fx = Fx::new();
    fx.envelope("hi");
    fx.model_used(Outcome::Ok, tool_use("toolu_1"), usage(100, 1000, 50, 20));
    assert_eq!(size_of(&fx), 1170);
}

#[test]
fn messages_after_the_last_model_step_add_their_estimate() {
    let mut fx = Fx::new();
    fx.envelope("hi");
    let m = fx.model_used(Outcome::Ok, tool_use("toolu_1"), usage(100, 1000, 50, 20));
    let at_model = fx.store.read(..).unwrap().len();
    fx.tool(m, "toolu_1", Outcome::Ok, text(&"x".repeat(3000)));
    fx.envelope("next");
    let after = fx.store.read(..).unwrap().split_off(at_model);
    let rendered = render_tail(&fx.store, &after).unwrap();
    let bytes = serde_json::to_vec(&rendered).unwrap().len() as u64;
    assert_eq!(size_of(&fx), 1170 + estimate(bytes, &fx.def.provider));
    assert!(size_of(&fx) > 1170 + 1000, "3000 bytes at 3 bytes per token");
}

#[test]
fn a_failed_model_step_leaves_the_last_ok_usage() {
    let mut fx = Fx::new();
    fx.model_used(Outcome::Ok, json!([{"type": "text", "text": "ok"}]), usage(10, 0, 0, 5));
    fx.envelope("go on");
    let before = size_of(&fx);
    fx.model(Outcome::Error, json!(null));
    assert_eq!(size_of(&fx), before);
    assert!(before > 15);
}

#[test]
fn usage_from_before_the_compaction_does_not_count() {
    // After a compaction, size() is below compact_at (compaction invariant
    // 5): the old context's usage must not carry over.
    let mut fx = Fx::new();
    fx.model_used(Outcome::Ok, tool_use("toolu_1"), usage(250_000, 0, 0, 100));
    assert_eq!(size_of(&fx), 250_100);
    let p = compaction::prefix(&fx.def, "sha256:000000000000", &registry(&fx.def), None);
    let direct = Direct::Emergency { handoff: "h".into() };
    compaction::run_direct(&mut fx.store, direct, p, &mut std::io::sink()).unwrap();
    assert_eq!(size_of(&fx), whole_request(&fx));
    assert!(size_of(&fx) < 10_000);
}

#[test]
fn size_of_a_head_with_no_prefix_names_the_fix() {
    let fx = Fx::new();
    let err = size(&fx.store, crate::Seq(1), &fx.def).unwrap_err();
    assert_eq!(err.code(), "db_corrupt");
    assert!(build(&fx.store, crate::Seq(1), 1).is_err());
}
