//! `procedure::call_definition` (`core/procedure.md`, Tests).

use serde_json::json;

use super::*;
use crate::definition::Reasoning;

const BASE: &str = "name = \"pm\"\nidentity = \"you plan\"\nmodel = \"m\"\nversion = 4\n\
                    provider.upstream = \"x\"\n\
                    tools.enabled = [\"read\", \"send\", \"set_timer\", \"codemode\"]\n\
                    channels.enabled = [\"web\"]\noperator.address = \"chat:dm/pm\"\n";

fn opts(v: &serde_json::Value) -> Opts {
    Opts::from_json(v).unwrap()
}

#[test]
fn the_profile_removes_the_tools_it_lacks_and_names_them() {
    let o = opts(&json!({"prompt": "p", "tools": ["send", "set_timer", "codemode"]}));
    let (text, removed) = call_definition(Some(BASE), &o, "run-1/c2-1").unwrap();
    let def = definition::parse(&text).unwrap();
    assert_eq!(def.tools.enabled, ["codemode"]);
    assert_eq!(removed, ["send", "set_timer"]);
    assert_eq!(def.name, "run-1/c2-1");
    assert_eq!(def.channels.enabled, Vec::<String>::new());
}

#[test]
fn the_base_tools_go_through_the_profile_too() {
    let (text, removed) =
        call_definition(Some(BASE), &opts(&json!({"prompt": "p"})), "run-1/c1-1").unwrap();
    assert_eq!(definition::parse(&text).unwrap().tools.enabled, ["read", "codemode"]);
    assert_eq!(removed, ["send", "set_timer"]);
}

#[test]
fn each_option_is_set_over_the_base() {
    let o = opts(&json!({
        "prompt": "p", "model": "m2",
        "context": {"identity": "you review", "js": "return { system: input.default };"},
        "harness": {"limits": {"turn_steps": 3}},
    }));
    let (text, _) = call_definition(Some(BASE), &o, "run-1/c1-1").unwrap();
    let def = definition::parse(&text).unwrap();
    assert_eq!((def.model.as_str(), def.identity.as_str()), ("m2", "you review"));
    assert_eq!(def.limits.turn_steps, Some(3));
    assert!(def.context.js.is_some());
}

#[test]
fn a_reasoning_level_is_set_over_the_base_and_a_bad_one_is_bad_args() {
    let o = opts(&json!({"prompt": "p", "reasoning": "high"}));
    let (text, _) = call_definition(Some(BASE), &o, "run-1/c1-1").unwrap();
    assert_eq!(definition::parse(&text).unwrap().reasoning, Some(Reasoning::High));
    // Not set: the base's level stands.
    let base = format!("{BASE}reasoning = \"low\"\n");
    let (text, _) =
        call_definition(Some(&base), &opts(&json!({"prompt": "p"})), "run-1/c1-1").unwrap();
    assert_eq!(definition::parse(&text).unwrap().reasoning, Some(Reasoning::Low));
    let err = Opts::from_json(&json!({"prompt": "p", "reasoning": "extreme"})).unwrap_err();
    assert!(err.contains("unknown variant"), "{err}");
    assert!(err.contains("reasoning"), "{err}");
}

#[test]
fn a_cmd_hook_is_refused_with_the_harness_text() {
    let o = opts(
        &json!({"prompt": "p", "harness": {"hooks": {"pre_step": [{"name": "g", "cmd": ["/bin/true"]}]}}}),
    );
    let e = call_definition(Some(BASE), &o, "run-1/c1-1").unwrap_err();
    assert_eq!(
        definition::render(&e).trim(),
        "hooks.pre_step \"g\": a procedure call runs JS hooks only. Give js, not cmd."
    );
}

#[test]
fn no_base_needs_the_required_fields() {
    let e = call_definition(None, &opts(&json!({"prompt": "p"})), "run-1/c1-1").unwrap_err();
    let fields: Vec<&str> = e.iter().map(|e| e.field.as_str()).collect();
    assert_eq!(fields, ["model", "harness.provider.upstream"]);
    let o = opts(&json!({"prompt": "p", "model": "m", "context": {"identity": "i"}}));
    let e = call_definition(None, &o, "run-1/c1-1").unwrap_err();
    assert_eq!(
        definition::render(&e).trim(),
        "harness.provider.upstream: is required: the call's definition pins no upstream. \
         Valid: harness: { provider: { upstream: \"anthropic\" } }."
    );
    let o = opts(&json!({"prompt": "p", "model": "m", "context": {"identity": "i"},
        "harness": {"provider": {"upstream": "x"}}}));
    call_definition(None, &o, "run-1/c1-1").unwrap();
}

#[test]
fn a_model_over_a_base_runs_on_the_base_upstream_for_it() {
    let base = format!(
        "{BASE}children.models = [\"cheap\", \"m2\"]\n\
         children.upstreams = {{ cheap = \"deepinfra/fp8\" }}\n"
    );
    let upstream = |o: &serde_json::Value| {
        let (text, _) = call_definition(Some(&base), &opts(o), "run-1/c1-1").unwrap();
        definition::parse(&text).unwrap().provider.upstream
    };
    assert_eq!(upstream(&json!({"prompt": "p", "model": "cheap"})), "deepinfra/fp8");
    assert_eq!(upstream(&json!({"prompt": "p", "model": "m2"})), "x", "provider.upstream");
    assert_eq!(upstream(&json!({"prompt": "p"})), "x");
    let given =
        json!({"prompt": "p", "model": "cheap", "harness": {"provider": {"upstream": "y"}}});
    let e = call_definition(Some(&base), &opts(&given), "run-1/c1-1").unwrap_err();
    assert!(definition::render(&e).contains("children.upstreams"), "the base pins cheap elsewhere");
    let replaced = json!({"prompt": "p", "harness": {"provider": {"cache_ttl": "5m"}}});
    let e = call_definition(Some(BASE), &opts(&replaced), "run-1/c1-1").unwrap_err();
    assert_eq!(e[0].field, "harness.provider.upstream", "harness.provider replaces the base's");
}

#[test]
fn bad_options_are_named() {
    let e = Opts::from_json(&json!({"prompt": "p", "modle": "m"})).unwrap_err();
    assert!(e.contains("modle") && e.contains("Valid keys"), "{e}");
    assert!(Opts::from_json(&json!({"model": "m"})).is_err(), "prompt is required");
    let long = "x".repeat(81);
    assert!(Opts::from_json(&json!({"prompt": "p", "label": long})).is_err());
    let o = opts(&json!({"prompt": "p", "harness": {"tools": {}}}));
    let e = call_definition(Some(BASE), &o, "run-1/c1-1").unwrap_err();
    assert_eq!(e[0].field, "harness.tools");
}
