//! The context function (`core/context.md`, "Context function"): where it
//! runs, what it stores, and its fallback. A fake [`Runtime`] stands in for
//! agentd's `QuickJS` child; agentd's plugin tests run the real one.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value as Json, json};

use super::tests::{Fx, def_text, parse, registry, round};
use super::{ContextFn, EMPTY_STATE, Parts, Render, build, default_blocks};
use crate::children::{ChildContext, Spawn, seed};
use crate::compaction::{self, Direct, Plan};
use crate::log::payloads::{
    AlertCode, CompactionReason, EffectPolicy, Outcome, Prefix, Response, StepCompleted, StepKind,
    StepOutput, StepStarted, StopReason, Usage,
};
use crate::log::{EventKind, NewEvent, StepLink};
use crate::plugin::{ErrorKind, PluginError, PluginRun, Ran, Runtime};
use crate::provider::serialize;
use crate::timefmt::Zone;
use crate::{Hash, Seq};

type Answer = dyn Fn(&Json) -> Result<Json, ErrorKind> + Send + Sync;

/// A runner that answers with `answer` and counts its runs.
struct Fake {
    answer: Box<Answer>,
    inputs: Mutex<Vec<Json>>,
}

fn run_of(source: &str) -> PluginRun {
    PluginRun {
        source: Hash::of(source.as_bytes()),
        runtime: "fake".into(),
        logs: "out: ran".into(),
        duration_ms: 1,
    }
}

impl Runtime for Fake {
    fn run(&self, source: &str, input: &Json, _: Duration, _: u64) -> Ran {
        self.inputs.lock().unwrap().push(input.clone());
        let output = (self.answer)(input).map_err(|kind| PluginError::new(kind, "Error: boom"));
        Ran { output, run: run_of(source) }
    }
}

fn fake(answer: impl Fn(&Json) -> Result<Json, ErrorKind> + Send + Sync + 'static) -> Arc<Fake> {
    Arc::new(Fake { answer: Box::new(answer), inputs: Mutex::default() })
}

fn defaults() -> Arc<Fake> {
    fake(|input| Ok(json!({ "system": input["default"] })))
}

fn two() -> Arc<Fake> {
    fake(|input| {
        let d = &input["default"];
        Ok(
            json!({ "system": [format!("{}\n\nAnswer in English.", d[0].as_str().unwrap()), "rules"] }),
        )
    })
}

/// `fx`'s prefix, with `context.js` run by `runner`.
fn render(fx: &Fx, runner: &Arc<Fake>) -> Render {
    let def = parse(&def_text("[context]\njs = 'return { system: input.default };'"));
    let prefix = compaction::prefix(&fx.def, "v2", &registry(&fx.def), None);
    let runner: Arc<dyn Runtime> = runner.clone();
    Render { prefix, function: ContextFn::of(&def, runner) }
}

fn emergency(fx: &mut Fx, r: impl Into<Render>) -> Seq {
    emergency_with(fx, r).0
}

/// As [`emergency`], with what `run_direct` wrote to stderr.
fn emergency_with(fx: &mut Fx, r: impl Into<Render>) -> (Seq, String) {
    let mut stderr = Vec::new();
    let direct = Direct::Emergency { handoff: "h".into() };
    let head = compaction::run_direct(&mut fx.store, direct, r, &mut stderr).unwrap();
    (head, String::from_utf8(stderr).unwrap())
}

fn stored(fx: &Fx) -> Prefix {
    super::start_at(&fx.store, fx.store.head().unwrap()).unwrap().prefix()
}

fn system_json(fx: &Fx) -> Json {
    let body: Json = serde_json::from_slice(&fx.bytes()).unwrap();
    body["system"].clone()
}

#[test]
fn a_function_that_returns_the_default_gives_the_bytes_of_no_function() {
    let mut fx = Fx::new();
    let p = compaction::prefix(&fx.def, "v2", &registry(&fx.def), None);
    emergency(&mut fx, p);
    round(&mut fx, 1);
    let plain = fx.bytes();
    let runner = defaults();
    let r = render(&fx, &runner);
    emergency(&mut fx, r);
    round(&mut fx, 1);
    assert_eq!(fx.bytes(), plain, "invariant 10");
    assert!(stored(&fx).system.is_some(), "the blocks are stored");
    assert_eq!(stored(&fx).plugin.unwrap().source, Hash::of(b"return { system: input.default };"));
}

#[test]
fn two_blocks_get_a_breakpoint_each_and_stay_fixed_until_the_next_compaction() {
    let mut fx = Fx::new();
    let runner = two();
    let r = render(&fx, &runner);
    emergency(&mut fx, r);
    let system = system_json(&fx);
    assert_eq!(system.as_array().unwrap().len(), 2);
    assert!(system[0]["text"].as_str().unwrap().ends_with("Answer in English."));
    assert_eq!(system[1]["text"], "rules");
    for block in system.as_array().unwrap() {
        assert_eq!(block["cache_control"]["type"], "ephemeral", "{block}");
    }
    for n in 0..50 {
        round(&mut fx, n);
    }
    assert_eq!(system_json(&fx), system, "50 steps later");
    assert_eq!(runner.inputs.lock().unwrap().len(), 1, "the function ran once");
}

#[test]
fn one_block_has_one_system_breakpoint() {
    let mut fx = Fx::new();
    let r = render(&fx, &fake(|_| Ok(json!({"system": ["all in one"]}))));
    emergency(&mut fx, r);
    let system = system_json(&fx);
    assert_eq!(
        system,
        json!([{"type": "text", "text": "all in one", "cache_control": {"type": "ephemeral", "ttl": "1h"}}])
    );
}

#[test]
fn a_changed_function_takes_effect_at_the_next_compaction() {
    let mut fx = Fx::new();
    let r = render(&fx, &fake(|_| Ok(json!({"system": ["old"]}))));
    emergency(&mut fx, r);
    round(&mut fx, 1);
    let new = render(&fx, &fake(|_| Ok(json!({"system": ["new"]}))));
    assert_eq!(system_json(&fx)[0]["text"], "old", "a new definition is not a new prefix");
    emergency(&mut fx, new);
    assert_eq!(system_json(&fx)[0]["text"], "new");
}

#[test]
fn a_stored_prefix_builds_without_the_function() {
    let mut fx = Fx::new();
    let runner = two();
    let r = render(&fx, &runner);
    emergency(&mut fx, r);
    round(&mut fx, 1);
    let before = fx.bytes();
    let head = fx.store.head().unwrap();
    for _ in 0..3 {
        let req = build(&fx.store, head, fx.def.max_tokens).unwrap();
        assert_eq!(serialize(&req, &fx.def.provider), before);
    }
    assert_eq!(runner.inputs.lock().unwrap().len(), 1, "build never runs it (H5)");
}

#[test]
fn the_input_has_the_parts_of_the_prefix() {
    let mut fx = Fx::new();
    let runner = defaults();
    let r = render(&fx, &runner);
    emergency(&mut fx, r);
    let input = runner.inputs.lock().unwrap()[0].clone();
    assert_eq!((input["v"].clone(), input["point"].clone()), (json!(1), json!("context")));
    assert_eq!(
        (input["agent"].clone(), input["reason"].clone()),
        (json!("pm"), json!("Emergency"))
    );
    assert_eq!(input["now"], crate::log::utc(fx.store.now()));
    assert_eq!(input["model"], "m");
    assert_eq!(input["definition"]["role"], "plans work");
    assert_eq!(input["state"], "", "state.md is empty, not missing");
    assert_eq!(input["handoff"], "h");
    assert!(input["tools"].as_array().unwrap().contains(&json!("read")), "{}", input["tools"]);
    let identity = input["identity"].as_str().unwrap();
    assert_eq!(input["default"], json!(default_blocks(identity, Some(""), "h")));
    assert_eq!(input["default"][1], EMPTY_STATE);
}

#[test]
fn a_failed_function_gives_the_default_blocks_and_one_alert_in_the_same_transaction() {
    let mut fx = Fx::new();
    let p = compaction::prefix(&fx.def, "v2", &registry(&fx.def), None);
    emergency(&mut fx, p);
    let plain = fx.bytes();
    let r = render(&fx, &fake(|_| Err(ErrorKind::Exception)));
    let (started, stderr) = emergency_with(&mut fx, r);
    assert_eq!(fx.bytes(), plain, "the default blocks");
    let prefix = stored(&fx);
    assert_eq!((prefix.system, prefix.plugin.map(|r| r.logs)), (None, Some("out: ran".into())));
    let events = fx.store.read(started..).unwrap();
    let alerts: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::AlertRaised(a) => Some((e.seq, a.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].1.code, AlertCode::ContextPluginFailed);
    assert_eq!(
        alerts[0].1.text,
        format!(
            "context.js failed at compaction {started}: exception: Error: boom. This context has \
             the default system blocks until the next compaction. Fix context.js in the \
             definition, then run daffy compact pm."
        )
    );
    let completed = events.iter().find(|e| e.kind.name() == "compaction_completed").unwrap();
    assert!(alerts[0].0 > completed.seq, "after compaction_completed, in its transaction");
    assert_eq!(stderr, format!("{}\n", alerts[0].1.line()), "one stderr line after the commit");
}

#[test]
fn bad_output_is_the_fallback_too() {
    for out in [
        json!({"system": ["a", "b", "c", "d"]}),
        json!({"system": ["a", ""]}),
        json!({"system": []}),
        json!({"system": ["a"], "tools": []}),
        json!(["a"]),
        json!({"system": [1]}),
    ] {
        let fx = Fx::new();
        let r = render(&fx, &fake(move |_| Ok(out.clone())));
        let parts =
            Parts { reason: "Threshold", now: crate::Timestamp(0), state: None, handoff: "" };
        let (prefix, failed) = r.render(&parts);
        let failed = failed.expect("bad output fails");
        assert_eq!(failed.error.kind, ErrorKind::BadOutput, "{}", failed.error);
        assert_eq!(prefix.system, None);
        assert!(prefix.plugin.is_some(), "the run is kept for its logs");
    }
}

/// Opens a fork and logs its final message with `handoff`.
fn fork_with_handoff(fx: &mut Fx, handoff: &str) -> compaction::Completion {
    let started = compaction::start(&mut fx.store, CompactionReason::Threshold).unwrap();
    let source = compaction::fork_source(started);
    let s = StepStarted {
        kind: StepKind::Model,
        input: json!({}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    let new = |k| NewEvent::new(k).source(source.clone());
    let id = fx.store.append(new(EventKind::StepStarted(s)).step(StepLink::This)).unwrap();
    let text = format!("<handoff>{handoff}</handoff>");
    let r = Response {
        id: "msg".into(),
        content: json!([{"type": "text", "text": text}]),
        stop_reason: StopReason::EndTurn,
        usage: Usage::default(),
        upstream: None,
    };
    let done = StepCompleted {
        outcome: Outcome::Ok,
        output: StepOutput::Model(r),
        duration_ms: 1,
        verified: false,
    };
    fx.store.append(new(EventKind::StepCompleted(done)).step(StepLink::Of(id))).unwrap();
    match compaction::plan(&fx.store, started, &fx.def, &Zone::utc()).unwrap() {
        Plan::Complete(done) => done,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_fork_completion_runs_the_function_on_its_handoff() {
    let mut fx = Fx::new();
    round(&mut fx, 1);
    let done = fork_with_handoff(&mut fx, "go on with the tests");
    let runner = two();
    let open = compaction::open(&fx.store).unwrap().unwrap();
    let r = render(&fx, &runner);
    let ended = compaction::complete(&mut fx.store, &open, done, r, &fx.def).unwrap();
    assert!(ended.alerts.is_empty(), "{:?}", ended.alerts);
    let input = runner.inputs.lock().unwrap()[0].clone();
    assert_eq!(
        (input["reason"].clone(), input["handoff"].clone()),
        (json!("Threshold"), json!("go on with the tests"))
    );
    assert_eq!(stored(&fx).system.unwrap()[1], "rules");
}

#[test]
fn a_failed_function_at_a_fork_completion_is_an_alert_of_the_compaction() {
    let mut fx = Fx::new();
    round(&mut fx, 1);
    let done = fork_with_handoff(&mut fx, "next");
    let open = compaction::open(&fx.store).unwrap().unwrap();
    let r = render(&fx, &fake(|_| Err(ErrorKind::Timeout)));
    let ended = compaction::complete(&mut fx.store, &open, done, r, &fx.def).unwrap();
    assert!(ended.head.is_some(), "the compaction completes (H9)");
    assert_eq!(ended.alerts.len(), 1);
    assert_eq!(ended.alerts[0].code, AlertCode::ContextPluginFailed);
    assert!(ended.alerts[0].text.contains(&format!("compaction {}: timeout:", open.started)));
    assert_eq!(stored(&fx).system, None);
}

#[test]
fn a_fresh_seed_has_the_functions_blocks_with_reason_seed() {
    let mut fx = Fx::new();
    round(&mut fx, 1);
    let step_id = fx.store.read(Seq(1)..).unwrap().iter().rev()
        .find(|e| matches!(&e.kind, EventKind::StepStarted(s) if matches!(s.kind, StepKind::Tool { .. })))
        .unwrap()
        .seq;
    let spawn = Spawn {
        parent: "pm",
        step_id,
        task: "count",
        context: ChildContext::Fresh,
        model: "m",
        reasoning: None,
    };
    let runner = two();
    let f = render(&fx, &runner).function.unwrap();
    let (s, alert) = seed(&fx.store, &fx.def, &spawn, Some(&f)).unwrap();
    assert_eq!(alert, None);
    let input = runner.inputs.lock().unwrap()[0].clone();
    assert_eq!((input["reason"].clone(), input["state"].clone()), (json!("Seed"), Json::Null));
    assert_eq!(s.system.as_ref().unwrap()[1], "rules");
    let req = s.request(fx.def.max_tokens).unwrap();
    assert_eq!(req.system.blocks, s.system.clone().unwrap());
    let back = crate::children::Seed::from_blob(&s.blob()).unwrap();
    assert_eq!(back, s, "the blocks are in the blob");
    // A fork of this parent sends the parent's bytes: no run.
    let fork = Spawn { context: ChildContext::Fork, ..spawn };
    seed(&fx.store, &fx.def, &fork, Some(&f)).unwrap();
    assert_eq!(runner.inputs.lock().unwrap().len(), 1);
}

#[test]
fn a_failed_function_on_a_fresh_seed_gives_the_default_blocks_and_the_alert() {
    let mut fx = Fx::new();
    round(&mut fx, 1);
    let step_id = fx.store.read(Seq(1)..).unwrap().iter().rev()
        .find(|e| matches!(&e.kind, EventKind::StepStarted(s) if matches!(s.kind, StepKind::Tool { .. })))
        .unwrap()
        .seq;
    let spawn = Spawn {
        parent: "pm",
        step_id,
        task: "count",
        context: ChildContext::Fresh,
        model: "m",
        reasoning: None,
    };
    let plain = seed(&fx.store, &fx.def, &spawn, None).unwrap().0;
    let f = render(&fx, &fake(|_| Err(ErrorKind::Exception))).function.unwrap();
    let (s, alert) = seed(&fx.store, &fx.def, &spawn, Some(&f)).unwrap();
    assert_eq!(
        (s.system.clone(), s.plugin.as_ref().map(|r| r.logs.as_str())),
        (None, Some("out: ran"))
    );
    let bytes = |s: &crate::children::Seed| {
        serialize(&s.request(fx.def.max_tokens).unwrap(), &fx.def.provider)
    };
    assert_eq!(bytes(&s), bytes(&plain), "the default blocks");
    let alert = alert.expect("the alert (H9)");
    assert_eq!(alert.code, AlertCode::ContextPluginFailed);
    assert_eq!(
        alert.text,
        format!(
            "context.js failed at the seed of subsession {step_id}: exception: Error: boom. That \
             subsession has the default system blocks until its first compaction. Fix context.js \
             in the definition: the next fresh subsession runs it again."
        )
    );
}
