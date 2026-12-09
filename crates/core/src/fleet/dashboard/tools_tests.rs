//! The Tools page's reads and the Overview's cells against a real store
//! and `fleet.db`.

use serde_json::json;

use super::*;
use crate::Clock as _;
use crate::children::ChildPath;
use crate::context::tests::{Fx, round};
use crate::fleet::dashboard::fixture::{call, fleet_db, replica_fx};
use crate::fleet::dashboard::{
    Effective, Views, context_view, harness_view, model_view, overview, trigger_view,
};
use crate::log::StepLink;
use crate::log::payloads::{
    EffectPolicy, Outcome, OutputBody, StepCompleted, StepKind, StepOutput, StepStarted, ToolCall,
    ToolOutput,
};

fn subject() -> Subject {
    Subject::of(ChildPath::parse("pm").unwrap())
}

/// A tool step's `step_started` with `input`; its step id.
fn start(fx: &mut Fx, tool: &str, input: serde_json::Value) -> Seq {
    let call = ToolCall { model_step: Seq(1), tool_use_id: "t".into() };
    let s = StepStarted {
        kind: StepKind::Tool { name: tool.into(), call },
        input,
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    fx.append(EventKind::StepStarted(s), StepLink::This)
}

fn complete(fx: &mut Fx, id: Seq) {
    let out = ToolOutput {
        body: OutputBody::Text { text: "started".into() },
        is_error: false,
        view: None,
        blocked_by: None,
    };
    let done = StepCompleted {
        outcome: Outcome::Ok,
        output: StepOutput::Tool(out),
        duration_ms: 7,
        verified: false,
    };
    fx.append(EventKind::StepCompleted(done), StepLink::Of(id));
}

#[test]
fn the_view_has_the_steps_in_flight_the_jobs_and_the_recent_tool_steps() {
    let mut fx = replica_fx();
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    round(&mut fx, 1);
    let job = start(&mut fx, "bash", json!({"command": "make all", "background": true}));
    complete(&mut fx, job);
    let open = start(&mut fx, "bash", json!({"command": "sleep 9"}));
    let v = tools_view(&fx.store, db.db(), &subject(), &fx.def, fx.clock.now()).unwrap();
    assert_eq!(v.in_flight.len(), 1);
    let f = &v.in_flight[0];
    assert_eq!((f.step_id, f.tool.as_deref(), f.attempt), (open, Some("bash"), 1));
    assert!(f.detail.contains("sleep 9"), "{}", f.detail);
    assert_eq!(v.background.len(), 1);
    assert_eq!((v.background[0].step_id, v.background[0].command.as_str()), (job, "make all"));
    let tools: Vec<&str> = v.recent.iter().map(|s| s.tool.as_str()).collect();
    assert_eq!(tools, ["bash", "echo"]);
    assert_eq!(v.recent[0].duration_ms, Some(7));
    assert_eq!(v.day.values().sum::<u64>(), 2);
    assert_eq!((v.enabled.clone(), v.grants), (fx.def.tools.enabled.clone(), 0));
    // The descriptions are the prefix's tools array's, first lines only.
    let read = v.descriptions.get("read").expect("the prefix's tools array has read");
    assert!(read.starts_with("Read a text file.") && !read.contains('\n'), "{read}");
}

#[test]
fn the_overviews_cells_are_the_values_of_the_five_views() {
    let mut fx = replica_fx();
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    round(&mut fx, 1);
    let now = fx.clock.now();
    call(&db, "pm", now.0, 2, "anthropic", 1500);
    call(&db, "pm/lead", now.0, 3, "anthropic", 500);
    let (store, s, def) = (&fx.store, subject(), &fx.def);
    let text = crate::context::tests::def_text("");
    let eff = Effective { text, def: def.clone(), base: None, narrowed: Vec::new() };
    let context = context_view(store, def).unwrap();
    let model = model_view(store, db.db(), &s, def, now).unwrap();
    let trigger = trigger_view(store, db.db(), &s, def).unwrap();
    let tools = tools_view(store, db.db(), &s, def, now).unwrap();
    let harness = harness_view(store, db.db(), &s, &eff, None, now).unwrap();
    let o = overview(Views {
        context: &context,
        model: &model,
        trigger: &trigger,
        tools: &tools,
        harness: &harness,
    });
    assert_eq!((o.context.tokens, o.context.compact_at), (context.tokens, context.compact_at));
    assert_eq!(o.context.head, context.start);
    assert_eq!((o.model.calls, o.model.cost_micros, o.model.children_cost_micros), (2, 2000, 500));
    assert_eq!(o.model.model, "m");
    assert_eq!(o.model.last_call.map(|c| c.step_id), Some(Seq(2)));
    assert_eq!(
        (o.trigger.waiting, o.trigger.channels.clone()),
        (0, vec![("cli".to_owned(), true)])
    );
    assert_eq!((o.tools.enabled, o.tools.day.clone()), (tools.enabled.len(), tools.day.clone()));
    assert_eq!((o.harness.turn_steps, o.harness.lag, o.harness.poisoned), (2, None, 0));
}
