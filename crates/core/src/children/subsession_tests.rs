//! `core/children.md`, "Subsession": a subsession's log opens on its seed
//! and its task, its first request is the seed then the task, and its end
//! reads the result off the log.

use serde_json::{Value as Json, json};

use super::subsession::{Summary, definition, open};
use super::*;
use crate::context::tests::{Fx, def_text, parse, round, text, tool_use};
use crate::context::{self, Start};
use crate::log::payloads::{
    EffectPolicy, InboxDelivered, Outcome as StepOutcome, Response, StepCompleted, StepKind,
    StepOutput, StepStarted, StopReason,
};
use crate::log::{EventKind, NewEvent, Source, StepLink, Store};
use crate::provider::{Role, Usage, serialize};
use crate::{Clock, Seq};

/// A parent that ran one round and then called a spawn: its request
/// before the spawn's model step, and the subsession of that spawn.
struct Child {
    parent: Fx,
    last: Vec<u8>,
    step_id: Seq,
    seed: Seed,
    store: Store,
    _dir: tempfile::TempDir,
}

fn child(context: ChildContext) -> Child {
    let mut parent = Fx::new();
    parent.envelope("plan M7");
    round(&mut parent, 1);
    let last = parent.bytes();
    let m = parent.model(StepOutcome::Ok, tool_use("toolu_spawn"));
    parent.tool(m, "toolu_spawn", StepOutcome::Ok, text("started"));
    let step_id = Seq(parent.store.last_seq().unwrap().get() - 1);
    let s = spawn(step_id, context);
    let seed = seed(&parent.store, &parent.def, &s, None).unwrap().0;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("agent.db");
    let path = format!("pm/sub-{step_id}");
    let mut store = Store::create_child(&db, &path, "pm", parent.clock.clone()).unwrap();
    store.transaction(|tx| open(tx, &s, &seed)).unwrap();
    Child { parent, last, step_id, seed, store, _dir: dir }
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

/// agentd's first delivery: the task's envelope.
fn deliver(c: &mut Child, text: &str) {
    let now = c.parent.clock.now();
    let d = InboxDelivered { items: vec![], now, more: 0, text: text.into() };
    c.store.append(NewEvent::new(EventKind::InboxDelivered(d))).unwrap();
}

/// A model step of `source` whose response is `content`, at `cost` USD.
fn model(store: &mut Store, source: &str, content: Json, cost: f64) -> Seq {
    model_with(store, source, content, cost, StopReason::EndTurn)
}

/// A model step of `source` that stopped at `stop`.
fn model_with(store: &mut Store, source: &str, content: Json, cost: f64, stop: StopReason) -> Seq {
    let started = StepStarted {
        kind: StepKind::Model,
        input: json!({}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    let src = Source::new(source);
    let start = NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This);
    let id = store.append(start.source(src.clone())).unwrap();
    let usage = Usage { cost: Some(cost), ..Usage::default() };
    let output = StepOutput::Model(Response {
        id: format!("msg_{id}"),
        content,
        stop_reason: stop,
        usage,
        upstream: None,
    });
    let done = StepCompleted { outcome: StepOutcome::Ok, output, duration_ms: 1, verified: false };
    let end = NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(id));
    store.append(end.source(src)).unwrap();
    id
}

#[test]
fn the_log_opens_on_its_seed_and_the_task_is_its_only_item() {
    let c = child(ChildContext::Fork);
    let head = c.store.head().unwrap();
    assert_eq!(head, Seq(1), "the head is subsession_seeded until a compaction");
    let Start::Seeded { seq, seed } = context::start_at(&c.store, head).unwrap() else {
        panic!("a seeded start")
    };
    assert_eq!((seq, &seed), (head, &c.seed));
    let kinds: Vec<_> = c.store.read(..).unwrap().into_iter().map(|e| e.kind).collect();
    let [
        EventKind::SubsessionSeeded(s),
        EventKind::StateChanged(st),
        EventKind::InboxReceived(item),
        EventKind::WakeDecided(_),
    ] = kinds.as_slice()
    else {
        panic!("{kinds:?}")
    };
    assert_eq!(
        (s.parent.as_str(), s.step_id, s.task.as_str()),
        ("pm", c.step_id, "review the diff")
    );
    assert_eq!(st.hash, crate::Hash::of(b""), "a subsession has no state.md");
    assert_eq!((item.source.as_str(), item.body.as_str()), ("parent", "review the diff"));
    assert_eq!(item.sender.as_deref(), Some("pm"));
    assert_eq!(item.meta, json!({"step_id": c.step_id.get()}));
}

#[test]
fn a_forked_subsessions_first_request_has_the_parents_bytes_before_the_role_block() {
    let mut c = child(ChildContext::Fork);
    deliver(&mut c, "<inbox>the task</inbox>");
    let mut req =
        context::build(&c.store, c.store.head().unwrap(), c.parent.def.max_tokens).unwrap();
    let last = req.messages.pop().unwrap();
    assert_eq!(serialize(&req, &c.parent.def.provider), c.last, "the parent's request");
    assert_eq!(last.role, Role::User);
    let role = role_block(&spawn(c.step_id, ChildContext::Fork), c.parent.def.children.result_max);
    assert_eq!(
        last.content,
        vec![
            json!({"type": "text", "text": role}),
            json!({"type": "text", "text": "<inbox>the task</inbox>"})
        ],
        "the task's envelope joins the role block"
    );
}

#[test]
fn a_subsession_keeps_its_steps_after_the_seed() {
    let mut c = child(ChildContext::Fresh);
    deliver(&mut c, "the task");
    let reply = json!([{"type": "text", "text": "looked"}]);
    model(&mut c.store, "agentd", reply.clone(), 0.0);
    let req = context::build(&c.store, c.store.head().unwrap(), c.parent.def.max_tokens).unwrap();
    assert_eq!(req.model, "cheap", "the seed's model");
    assert_eq!(req.messages.len(), 2, "{:?}", req.messages);
    assert_eq!(req.messages[1].role, Role::Assistant);
    assert_eq!(Json::Array(req.messages[1].content.clone()), reply);
}

#[test]
fn the_summary_is_the_last_model_text_and_every_cost() {
    let mut c = child(ChildContext::Fresh);
    assert_eq!(
        Summary::of(&c.store).unwrap().done(),
        End::Done { result: String::new(), step: Seq(0) }
    );
    model(&mut c.store, "agentd", json!([{"type": "text", "text": "first"}]), 0.5);
    let fork =
        model(&mut c.store, "compaction:1", json!([{"type": "text", "text": "handoff"}]), 0.25);
    let last = model(
        &mut c.store,
        "agentd",
        json!([{"type": "text", "text": "3 bugs"}, {"type": "tool_use", "id": "t", "name": "x", "input": {}}, {"type": "text", "text": "see notes.md"}]),
        0.25,
    );
    let s = Summary::of(&c.store).unwrap();
    assert_eq!((s.steps, s.cost_micros), (2, 1_000_000), "a fork's cost, not its steps");
    assert_eq!(s.last_step, Some(last));
    assert_ne!(s.last_step, Some(fork));
    assert_eq!(s.done(), End::Done { result: "3 bugs\nsee notes.md".into(), step: last });
    assert_eq!(
        s.failed("turn_steps"),
        End::Failed { reason: "turn_steps".into(), last_step: Some(last) }
    );
}

#[test]
fn a_turn_that_ends_on_a_refusal_with_nothing_sent_is_failed_not_done() {
    let mut c = child(ChildContext::Fresh);
    let refused = model_with(&mut c.store, "agentd", json!([]), 0.0, StopReason::Refusal);
    let s = Summary::of(&c.store).unwrap();
    assert_eq!(s.refused, Some(refused));
    assert_eq!(
        s.done(),
        End::Failed {
            reason: format!("the model refused at step {refused} and sent nothing"),
            last_step: Some(refused),
        }
    );
    // A later step that says something is the result: the turn went on.
    let last = model(&mut c.store, "agentd", json!([{"type": "text", "text": "done"}]), 0.0);
    let s = Summary::of(&c.store).unwrap();
    assert_eq!(s.refused, None);
    assert_eq!(s.done(), End::Done { result: "done".into(), step: last });
}

#[test]
fn a_refusal_that_carries_text_or_a_tool_call_is_not_a_silent_end() {
    let mut c = child(ChildContext::Fresh);
    model_with(
        &mut c.store,
        "agentd",
        json!([{"type": "text", "text": "I cannot help with that."}]),
        0.0,
        StopReason::Refusal,
    );
    let s = Summary::of(&c.store).unwrap();
    assert_eq!(s.refused, None);
    assert!(matches!(s.done(), End::Done { result, .. } if !result.is_empty()));

    let tool = model_with(
        &mut c.store,
        "agentd",
        json!([{"type": "tool_use", "id": "t", "name": "read", "input": {}}]),
        0.0,
        StopReason::Refusal,
    );
    let s = Summary::of(&c.store).unwrap();
    assert_eq!(s.refused, None);
    assert_eq!(s.done(), End::Done { result: String::new(), step: tool });
}

#[test]
fn a_subsession_runs_on_the_parents_definition_with_the_spawns_tools_and_model() {
    let parent =
        def_text("[tools]\nenabled = [\"read\", \"bash\", \"send\"]\n[children]\nresult_max = 900");
    let s = spawn(Seq(12), ChildContext::Fresh);
    let tools = vec!["read".to_owned()];
    let text = definition(&parent, &s, &tools, Some("/w/.daffy/worktrees/12")).unwrap();
    let (p, d) = (parse(&parent), parse(&text));
    assert_eq!((d.name.as_str(), d.model.as_str()), ("pm", "cheap"));
    assert_eq!(d.tools.enabled, tools);
    assert_eq!(d.tools.workdir, std::path::Path::new("/w/.daffy/worktrees/12"));
    assert!(d.channels.enabled.is_empty(), "it reports through its result");
    assert_eq!(d.identity, format!("{}\n\n{}", p.identity, role_block(&s, 900)));
    assert_eq!((d.role.as_str(), d.children.result_max), (p.role.as_str(), 900));
    let shared = definition(&parent, &s, &tools, None).unwrap();
    assert_eq!(parse(&shared).tools.workdir, p.tools.workdir, "no worktree: the parent's");
    let err = definition("name = 3", &s, &tools, None).unwrap_err();
    assert_eq!(err[0].field, "name", "{err:?}");
}

#[test]
fn a_subsession_on_a_smaller_window_model_compacts_before_its_window() {
    // core/compaction.md, "Model windows": the parent's thresholds are not
    // the child's when the child's model has a smaller window.
    let parent = def_text(
        "[compaction.models]\n\"cheap\" = 200000\n\
         [children]\nmodels = [\"cheap\"]\nresult_max = 900",
    );
    let s = spawn(Seq(12), ChildContext::Fresh);
    let text = definition(&parent, &s, &["read".to_owned()], None).unwrap();
    let d = parse(&text);
    assert_eq!((d.compaction.max_tokens, d.compaction.compact_at), (60_000, 53_400));
    assert_eq!(d.compaction.keep_tokens, 4_000);
    assert!(d.compaction.compact_at < 200_000, "it compacts before the model's window");
    let p = parse(&parent);
    assert_eq!((p.compaction.max_tokens, p.compaction.compact_at), (300_000, 267_000));
}

#[test]
fn a_subsession_drops_the_windows_of_models_it_does_not_run_on() {
    // The parent's own model is not the child's, and a window for a model
    // the child cannot name is not valid in its definition.
    let parent = def_text(
        "[compaction.models]\n\"m\" = 1000000\n\"cheap\" = 200000\n\
         [children]\nmodels = [\"cheap\"]",
    );
    let s = spawn(Seq(12), ChildContext::Fresh);
    let text = definition(&parent, &s, &["read".to_owned()], None).unwrap();
    let d = parse(&text);
    assert_eq!(d.compaction.models.len(), 1);
    assert!(d.compaction.models.contains_key("cheap"), "{:?}", d.compaction.models);
    assert_eq!((d.compaction.max_tokens, d.compaction.compact_at), (60_000, 53_400));
}
