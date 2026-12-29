//! The fork from the log: `plan`, `fork_request`, `complete`, `fail`,
//! `choose_head`, `should_compact` and `emergency`. The loop's runs of the
//! planned steps are tested in agentd.

use serde_json::{Value as Json, json};

use crate::context::tests::{Fx, def_text, parse, registry, text, tool_use};
use crate::context::{self, build};
use crate::log::payloads::{
    AlertCode, AlertRaised, CompactionReason, CompactionTokens, EffectPolicy, Outcome, Response,
    StepCompleted, StepKind, StepOutput, StepStarted, StopReason, ToolCall, ToolOutput, Usage,
};
use crate::log::{Event, EventKind, NewEvent, Source, StepLink};
use crate::provider::{Role, serialize};
use crate::timefmt::Zone;
use crate::{Hash, Seq, definition, state};

use super::{
    Open, Plan, after_compaction, choose_head, complete, emergency, fail, fork_request,
    fork_source, old_upstream, open, plan, prefix, rearm_at, should_compact, start,
};

fn append(fx: &mut Fx, kind: EventKind, step: StepLink, source: &Source) -> Seq {
    fx.store.append(NewEvent::new(kind).step(step).source(source.clone())).unwrap()
}

/// A model step of `source` that ends `Ok` with `content`.
fn model(fx: &mut Fx, source: &Source, content: Json) -> Seq {
    let started = StepStarted {
        kind: StepKind::Model,
        input: json!({}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    let id = append(fx, EventKind::StepStarted(started), StepLink::This, source);
    let r = Response {
        id: "msg".into(),
        content,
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
    append(fx, EventKind::StepCompleted(done), StepLink::Of(id), source);
    id
}

/// A tool step of `source` for `use_id` of `model_step`.
fn tool(fx: &mut Fx, source: &Source, model_step: Seq, use_id: &str) -> Seq {
    let call = ToolCall { model_step, tool_use_id: use_id.into() };
    let started = StepStarted {
        kind: StepKind::Tool { name: "read".into(), call },
        input: json!({}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    let id = append(fx, EventKind::StepStarted(started), StepLink::This, source);
    let out = ToolOutput { body: text("ok"), is_error: false, view: None, blocked_by: None };
    let done = StepCompleted {
        outcome: Outcome::Ok,
        output: StepOutput::Tool(out),
        duration_ms: 1,
        verified: false,
    };
    append(fx, EventKind::StepCompleted(done), StepLink::Of(id), source);
    id
}

fn said(t: &str) -> Json {
    json!([{"type": "text", "text": t}])
}

fn opened(fx: &Fx) -> Open {
    open(&fx.store).unwrap().unwrap()
}

fn kinds(events: &[Event]) -> Vec<&'static str> {
    events.iter().map(|e| e.kind.name()).collect()
}

/// A turn: an envelope, a model step that reads, the result, the end.
fn turn(fx: &mut Fx, n: usize) {
    fx.envelope(&format!("item {n}"));
    let id = format!("toolu_{n}");
    let m = fx.model(Outcome::Ok, tool_use(&id));
    fx.tool(m, &id, Outcome::Ok, text(&format!("out {n}")));
    fx.model(Outcome::Ok, said(&format!("done {n}")));
}

fn now_prefix(fx: &Fx) -> crate::log::payloads::Prefix {
    prefix(&fx.def, "v2", &registry(&fx.def), None)
}

/// The bytes the head search summed before it shared one tool-call map: each
/// event rendered as a tail of one event.
fn per_event_bytes(fx: &Fx, events: &[Event]) -> Vec<u64> {
    events
        .iter()
        .map(|e| {
            let msgs = context::render_tail(&fx.store, std::slice::from_ref(e)).unwrap();
            let n = if msgs.is_empty() { 0 } else { serde_json::to_vec(&msgs).unwrap().len() };
            u64::try_from(n).unwrap()
        })
        .collect()
}

fn finish(fx: &mut Fx, done: super::Completion) -> super::Ended {
    let (o, p) = (opened(fx), now_prefix(fx));
    complete(&mut fx.store, &o, done, p, &fx.def).unwrap()
}

#[test]
fn the_fork_request_is_the_last_context_plus_the_prompt_with_the_same_tools_and_system() {
    let mut fx = Fx::new();
    turn(&mut fx, 1);
    let last = fx.request();
    let started = start(&mut fx.store, CompactionReason::Operator).unwrap();
    let req = fork_request(&fx.store, started, &fx.def, &Zone::utc()).unwrap();
    assert_eq!(req.tools.get(), last.tools.get());
    assert_eq!((&req.system, &req.model), (&last.system, &last.model));
    assert_eq!(req.messages[..last.messages.len()], last.messages[..]);
    let added = &req.messages[last.messages.len()..];
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].role, Role::User);
    assert_eq!(added[0].content[0]["text"], super::prompt(&fx.def));
    let started_event = opened(&fx);
    assert_eq!(started_event.started, started);
    assert_eq!(started_event.event.model.0, "m");
}

#[test]
fn a_fork_runs_its_tools_then_completes_with_one_archive_added_per_block() {
    let mut fx = Fx::new();
    turn(&mut fx, 1);
    let started = start(&mut fx.store, CompactionReason::Threshold).unwrap();
    let src = fork_source(started);
    let zone = Zone::utc();
    assert!(matches!(
        plan(&fx.store, started, &fx.def, &zone).unwrap(),
        Plan::Model { steps: 0, .. }
    ));
    let calls =
        json!([{"type": "tool_use", "id": "f1", "name": "read", "input": {"path": "state.md"}}]);
    let m = model(&mut fx, &src, calls);
    let Plan::Tools(open_calls) = plan(&fx.store, started, &fx.def, &zone).unwrap() else {
        panic!("tools")
    };
    assert_eq!(open_calls[0].call.tool_use_id, "f1");
    tool(&mut fx, &src, m, "f1");
    let Plan::Model { request, steps: 2 } = plan(&fx.store, started, &fx.def, &zone).unwrap()
    else {
        panic!("model")
    };
    assert_eq!(request.messages.last().unwrap().content[0]["type"], "tool_result");
    model(
        &mut fx,
        &src,
        said(
            "<archive about=\"2026-10-20\">a</archive><archive>b</archive><handoff>next: c</handoff>",
        ),
    );
    let Plan::Complete(done) = plan(&fx.store, started, &fx.def, &zone).unwrap() else {
        panic!("complete")
    };
    assert_eq!(done.fork_steps, 3);
    let ended = finish(&mut fx, done);
    assert_eq!(ended.alerts, []);
    let after = fx.store.tail(started).unwrap();
    let tail_kinds = kinds(&after);
    let n = tail_kinds.len();
    assert_eq!(tail_kinds[n - 3..], ["archive_added", "archive_added", "compaction_completed"]);
    assert!(after[n - 3..n - 1].iter().all(|e| e.source == src), "generated: fork source");
    let head = fx.store.head().unwrap();
    assert_eq!(Some(head), ended.head);
    let (_, c) = context::completed_at(&fx.store, head).unwrap().unwrap();
    assert_eq!(
        (c.started, c.handoff.as_str(), c.prefix.definition.as_str()),
        (started, "next: c", "v2")
    );
    assert_eq!(open(&fx.store).unwrap(), None);
    assert!(
        fx.request()
            .messages
            .iter()
            .all(|m| !Json::from(m.content.clone()).to_string().contains("f1"))
    );
}

#[test]
fn a_bad_final_message_gets_the_error_once_then_the_compaction_fails() {
    let mut fx = Fx::new();
    turn(&mut fx, 1);
    let head = fx.store.head().unwrap();
    let started = start(&mut fx.store, CompactionReason::Threshold).unwrap();
    let src = fork_source(started);
    let zone = Zone::utc();
    model(&mut fx, &src, said("<archive>a</archive> no handoff"));
    let Plan::Model { request, .. } = plan(&fx.store, started, &fx.def, &zone).unwrap() else {
        panic!("a retry")
    };
    let last = request.messages.last().unwrap();
    assert_eq!(last.role, Role::User);
    assert!(last.content[0]["text"].as_str().unwrap().contains("no <handoff> block"));
    model(&mut fx, &src, said("still none"));
    let Plan::Fail(error) = plan(&fx.store, started, &fx.def, &zone).unwrap() else {
        panic!("fail")
    };
    let ended = fail(&mut fx.store, started, &error, &fx.def).unwrap();
    assert!(ended.alerts.is_empty(), "1 failure of max_failures 3");
    let events = fx.store.tail(started).unwrap();
    assert_eq!(kinds(&events).last(), Some(&"compaction_failed"));
    assert!(!kinds(&events).contains(&"archive_added"));
    assert_eq!(fx.store.head().unwrap(), head, "the head does not move");
}

#[test]
fn max_failures_in_a_row_raise_the_alert_and_pause() {
    let mut fx = Fx::new();
    for _ in 0..3 {
        let started = start(&mut fx.store, CompactionReason::Operator).unwrap();
        fail(&mut fx.store, started, "no handoff", &fx.def).unwrap();
    }
    let events = fx.store.read(..).unwrap();
    let alerts: Vec<AlertCode> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::AlertRaised(a) => Some(a.code),
            _ => None,
        })
        .collect();
    assert_eq!(alerts, [AlertCode::CompactionFailed, AlertCode::Paused]);
    assert!(crate::control::paused(&fx.store).unwrap().is_some());
}

#[test]
fn state_over_the_cap_twice_completes_and_raises_state_over_cap() {
    let mut fx = Fx::new();
    turn(&mut fx, 1);
    let big = "s".repeat(30_000);
    fx.store
        .transaction(|tx| {
            let s = state::changed(
                tx.db(),
                Hash::of(big.as_bytes()),
                big.clone(),
                crate::log::payloads::ChangeCause::Step,
            )?;
            tx.append(NewEvent::new(EventKind::StateChanged(s)))
        })
        .unwrap();
    let started = start(&mut fx.store, CompactionReason::Threshold).unwrap();
    let src = fork_source(started);
    let zone = Zone::utc();
    model(&mut fx, &src, said("<handoff>h</handoff>"));
    assert!(matches!(plan(&fx.store, started, &fx.def, &zone).unwrap(), Plan::Model { .. }));
    model(&mut fx, &src, said("<handoff>h</handoff>"));
    let Plan::Complete(done) = plan(&fx.store, started, &fx.def, &zone).unwrap() else {
        panic!("complete")
    };
    let ended = finish(&mut fx, done);
    assert_eq!(ended.alerts[0].code, AlertCode::StateOverCap);
    assert!(ended.alerts[0].text.contains("30000"), "{}", ended.alerts[0].text);
    assert_eq!(should_compact(&fx.store, &fx.def, &now_prefix(&fx), false).unwrap(), None);
}

#[test]
fn a_fork_that_never_ends_fails_at_max_steps() {
    let mut fx = Fx::new();
    let def = parse(&def_text("[compaction]\nmax_steps = 2"));
    let started = start(&mut fx.store, CompactionReason::Operator).unwrap();
    let src = fork_source(started);
    let zone = Zone::utc();
    let m = model(&mut fx, &src, tool_use("f1"));
    tool(&mut fx, &src, m, "f1");
    let Plan::Fail(error) = plan(&fx.store, started, &def, &zone).unwrap() else { panic!("fail") };
    assert!(error.contains("compaction.max_steps (2)"), "{error}");
}

#[test]
fn choose_head_never_splits_a_tool_use_from_its_result() {
    let mut fx = Fx::new();
    let agentd = Source::agentd();
    let def = parse(&def_text("[compaction]\nkeep_tokens = 400"));
    let first = fx.envelope("first");
    fx.model(Outcome::Ok, said(&"old ".repeat(2_000)));
    // A delivery between a tool_use and its result: no cut before it.
    let m = fx.model(Outcome::Ok, tool_use("t1"));
    let call = ToolCall { model_step: m, tool_use_id: "t1".into() };
    let started_tool = StepStarted {
        kind: StepKind::Tool { name: "echo".into(), call },
        input: json!({}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    let t = append(&mut fx, EventKind::StepStarted(started_tool), StepLink::This, &agentd);
    let spanned = fx.envelope("during the tool");
    let out = ToolOutput { body: text("r"), is_error: false, view: None, blocked_by: None };
    let done = StepCompleted {
        outcome: Outcome::Ok,
        output: StepOutput::Tool(out),
        duration_ms: 1,
        verified: false,
    };
    append(&mut fx, EventKind::StepCompleted(done), StepLink::Of(t), &agentd);
    fx.model(Outcome::Ok, said("ok"));
    let kept = fx.envelope("last");
    fx.model(Outcome::Ok, said("bye"));
    let old_head = fx.store.head().unwrap();
    let started = start(&mut fx.store, CompactionReason::Threshold).unwrap();
    let head = choose_head(&fx.store, old_head, started, &def).unwrap();
    assert_ne!(head, Seq(spanned.get() - 1));
    assert_eq!(head, Seq(kept.get() - 1));
    let loose = parse(&def_text(
        "[compaction]\nmax_tokens = 3000000\ncompact_at = 2000000\nkeep_tokens = 1000000",
    ));
    assert_eq!(choose_head(&fx.store, old_head, started, &loose).unwrap(), Seq(first.get() - 1));
    let none = parse(&def_text("[compaction]\nkeep_tokens = 1"));
    assert_eq!(choose_head(&fx.store, old_head, started, &none).unwrap(), started);
}

#[test]
fn choose_head_gives_the_same_head_with_a_shared_tool_call_map() {
    let mut fx = Fx::new();
    let first = fx.envelope("one");
    fx.model(Outcome::Ok, said(&"a ".repeat(300)));
    let m = fx.model(Outcome::Ok, tool_use("t1"));
    fx.tool(m, "t1", Outcome::Ok, text(&"r ".repeat(200)));
    let m = fx.model(Outcome::Ok, tool_use("t2"));
    fx.tool(m, "t2", Outcome::Ok, text(&"s ".repeat(200)));
    let second = fx.envelope("two");
    fx.model(Outcome::Ok, said("ok"));
    let old_head = fx.store.head().unwrap();
    let started = start(&mut fx.store, CompactionReason::Threshold).unwrap();
    let events: Vec<Event> = fx
        .store
        .read(old_head.next()..started)
        .unwrap()
        .into_iter()
        .filter(|e| !e.source.as_str().starts_with(context::FORK_SOURCE))
        .collect();
    // The bytes each event of the tail rendered as a one-event tail: the cut
    // before `second` keeps exactly those from `second` on, so a keep_tokens
    // of that estimate takes it and one token less leaves no boundary.
    let bytes = per_event_bytes(&fx, &events);
    let at = events.iter().position(|e| e.seq == second).unwrap();
    let from_second: u64 = bytes[at..].iter().sum();
    let keep = from_second.div_ceil(u64::from(fx.def.provider.bytes_per_token));
    assert!(keep > 1, "keep_tokens {keep}");
    let def = parse(&def_text(&format!("[compaction]\nkeep_tokens = {keep}")));
    assert_eq!(choose_head(&fx.store, old_head, started, &def).unwrap(), Seq(second.get() - 1));
    let under = parse(&def_text(&format!("[compaction]\nkeep_tokens = {}", keep - 1)));
    assert_eq!(choose_head(&fx.store, old_head, started, &under).unwrap(), started);
    let loose = parse(&def_text(
        "[compaction]\nmax_tokens = 3000000\ncompact_at = 2000000\nkeep_tokens = 1000000",
    ));
    assert_eq!(choose_head(&fx.store, old_head, started, &loose).unwrap(), Seq(first.get() - 1));
}

#[test]
fn should_compact_checks_model_switch_then_operator_then_threshold() {
    let mut fx = Fx::new();
    let low = parse(&def_text("[compaction]\ncompact_at = 5000\nkeep_tokens = 1"));
    let same = now_prefix(&fx);
    assert_eq!(should_compact(&fx.store, &low, &same, false).unwrap(), None, "no step yet");
    turn(&mut fx, 1);
    fx.model_used(Outcome::Ok, said("big"), Usage { input_tokens: 10_000, ..Usage::default() });
    assert_eq!(
        should_compact(&fx.store, &low, &same, false).unwrap(),
        Some(CompactionReason::Threshold)
    );
    assert_eq!(
        should_compact(&fx.store, &low, &same, true).unwrap(),
        Some(CompactionReason::Operator)
    );
    let text = def_text("").replace("model = \"m\"", "model = \"m2\"");
    let switched = parse(&text);
    let p = prefix(&switched, &definition::version(&text), &registry(&switched), None);
    assert_eq!(
        should_compact(&fx.store, &switched, &p, true).unwrap(),
        Some(CompactionReason::ModelSwitch)
    );
    assert_eq!(should_compact(&fx.store, &fx.def, &same, false).unwrap(), None);
}

#[test]
fn a_declared_window_compacts_the_context_before_the_model_rejects_it() {
    // core/compaction.md, "Model windows": a window scales the thresholds
    // under it, so Threshold fires before the provider rejects a request
    // that the parent's 267000 would have let through.
    let mut fx = Fx::new();
    let narrow = parse(&def_text("[compaction.models]\n\"m\" = 200000"));
    assert_eq!((narrow.compaction.max_tokens, narrow.compaction.compact_at), (60_000, 53_400));
    let same = now_prefix(&fx);
    turn(&mut fx, 1);
    fx.model_used(Outcome::Ok, said("big"), Usage { input_tokens: 120_000, ..Usage::default() });
    assert_eq!(
        should_compact(&fx.store, &narrow, &same, false).unwrap(),
        Some(CompactionReason::Threshold)
    );
    assert_eq!(
        should_compact(&fx.store, &fx.def, &same, false).unwrap(),
        None,
        "a model with no declared window keeps the parent's threshold"
    );
}

#[test]
fn a_model_switch_moves_the_head_to_compaction_started() {
    let mut fx = Fx::new();
    turn(&mut fx, 1);
    let text = def_text("").replace("model = \"m\"", "model = \"m2\"");
    let new = parse(&text);
    let started = start(&mut fx.store, CompactionReason::ModelSwitch).unwrap();
    model(&mut fx, &fork_source(started), said("<handoff>h</handoff>"));
    let Plan::Complete(done) = plan(&fx.store, started, &fx.def, &Zone::utc()).unwrap() else {
        panic!("complete")
    };
    let p = prefix(&new, "v2", &registry(&new), None);
    let o = opened(&fx);
    complete(&mut fx.store, &o, done, p, &new).unwrap();
    assert_eq!(fx.store.head().unwrap(), started);
    let req = build(&fx.store, started, 100).unwrap();
    assert_eq!(req.model, "m2");
    assert!(req.messages.is_empty(), "no old-model block");
}

#[test]
fn a_model_switch_fork_pins_the_old_models_upstream() {
    // daffy-9a36: model and upstream change in one version.
    let mut fx = Fx::new();
    turn(&mut fx, 1);
    let text = def_text("")
        .replace("model = \"m\"", "model = \"m2\"")
        .replace("upstream = \"anthropic\"", "upstream = \"deepinfra/fp8\"");
    let new = parse(&text);
    let started = start(&mut fx.store, CompactionReason::ModelSwitch).unwrap();
    let req = fork_request(&fx.store, started, &new, &Zone::utc()).unwrap();
    assert_eq!(req.model, "m");
    let body: Json = serde_json::from_slice(&serialize(&req, &new.provider)).unwrap();
    assert_eq!(body["provider"]["order"], json!(["anthropic"]));
    // Without a switch, the fork pins the definition's upstream.
    let same = parse(&def_text("").replace("\"anthropic\"", "\"deepinfra/fp8\""));
    assert_eq!(fork_request(&fx.store, started, &same, &Zone::utc()).unwrap().upstream, None);
}

#[test]
fn a_prefix_without_an_upstream_falls_back_to_the_definitions_pin_for_its_model() {
    let new = parse(
        &def_text("[children]\nmodels = [\"m2\", \"m\"]\nupstreams = { m = \"bedrock\" }")
            .replace("model = \"m\"", "model = \"m2\""),
    );
    let mut old = prefix(&parse(&def_text("")), "v1", &registry(&new), None);
    assert_eq!(old_upstream(&new, &old).as_deref(), Some("anthropic"));
    old.upstream = None;
    assert_eq!(old_upstream(&new, &old).as_deref(), Some("bedrock"));
    old.model.0 = "m2".into();
    assert_eq!(old_upstream(&new, &old), None);
}

#[test]
fn a_compaction_mid_turn_with_nothing_kept_wakes_the_agent() {
    let mut fx = Fx::new();
    fx.envelope("go");
    let m = fx.model(Outcome::Ok, tool_use("t1"));
    fx.tool(m, "t1", Outcome::Ok, text(&"r".repeat(200_000)));
    let started = start(&mut fx.store, CompactionReason::Threshold).unwrap();
    model(&mut fx, &fork_source(started), said("<handoff>finish t1</handoff>"));
    let Plan::Complete(done) = plan(&fx.store, started, &fx.def, &Zone::utc()).unwrap() else {
        panic!("complete")
    };
    finish(&mut fx, done);
    assert_eq!(fx.store.head().unwrap(), started);
    assert!(crate::inbox::should_wake(&fx.store, None, crate::Timestamp(0)).unwrap());
}

#[test]
fn an_emergency_ends_an_open_fork_and_moves_the_head_with_the_fixed_handoff() {
    let mut fx = Fx::new();
    turn(&mut fx, 1);
    let fork = start(&mut fx.store, CompactionReason::Threshold).unwrap();
    let now = crate::Timestamp(1_761_400_000_000);
    let p = now_prefix(&fx);
    let head =
        emergency(&mut fx.store, p, "context too big", now, &Zone::utc(), &mut std::io::sink())
            .unwrap();
    let events = fx.store.tail(fork).unwrap();
    assert_eq!(kinds(&events), ["compaction_failed", "compaction_started", "compaction_completed"]);
    assert_eq!(head, events[1].seq);
    assert_eq!(fx.store.head().unwrap(), head);
    let (_, c) = context::completed_at(&fx.store, head).unwrap().unwrap();
    assert_eq!(
        c.handoff,
        "emergency compaction by the operator at 2025-10-25 13:46 +00:00: context too big. The earlier context is gone. Read state.md, and use search for earlier events."
    );
}

#[test]
fn a_compaction_that_leaves_the_context_over_compact_at_alerts_once_and_waits_to_rearm() {
    let mut fx = Fx::new();
    let head = fx.store.head().unwrap();
    // compact_at just over the first context; the handoff alone passes it.
    let at = after_compaction(&fx.store, head, &fx.def).unwrap() + 300;
    let def = parse(&def_text(&format!("[compaction]\ncompact_at = {at}\nkeep_tokens = 1")));
    let used = |n: u64| Usage { input_tokens: n, ..Usage::default() };
    turn(&mut fx, 1);
    fx.model_used(Outcome::Ok, said("big"), used(at));
    let same = now_prefix(&fx);
    let threshold = Some(CompactionReason::Threshold);
    assert_eq!(should_compact(&fx.store, &def, &same, false).unwrap(), threshold);
    let started = start(&mut fx.store, CompactionReason::Threshold).unwrap();
    let big = "h".repeat(3_000);
    model(&mut fx, &fork_source(started), said(&format!("<handoff>{big}</handoff>")));
    let Plan::Complete(done) = plan(&fx.store, started, &def, &Zone::utc()).unwrap() else {
        panic!("complete")
    };
    let o = opened(&fx);
    let ended = complete(&mut fx.store, &o, done, same.clone(), &def).unwrap();
    let after = after_compaction(&fx.store, ended.head.unwrap(), &def).unwrap();
    assert!(after >= at, "{after} < {at}");
    let rearm = rearm_at(after, &def).unwrap();
    assert_eq!(rearm, after + (def.compaction.max_tokens - after) / 2);
    // The alert measures the context as the log gives it after the commit.
    assert_eq!(ended.alerts, [AlertRaised::compaction_ineffective(after, at, Some(rearm))]);
    // The agent works on: steps over compact_at but under the re-arm point
    // do not compact again.
    assert_eq!(should_compact(&fx.store, &def, &same, false).unwrap(), None);
    turn(&mut fx, 2);
    fx.model_used(Outcome::Ok, said("more"), used(after + 1));
    assert_eq!(should_compact(&fx.store, &def, &same, false).unwrap(), None);
    fx.model_used(Outcome::Ok, said("much more"), used(rearm));
    assert_eq!(should_compact(&fx.store, &def, &same, false).unwrap(), threshold);
    let alerts: Vec<AlertCode> = (fx.store.read(..).unwrap().into_iter())
        .filter_map(|e| match e.kind {
            EventKind::AlertRaised(a) => Some(a.code),
            _ => None,
        })
        .collect();
    assert_eq!(alerts, [AlertCode::CompactionIneffective]);
}

#[test]
fn a_compaction_under_compact_at_raises_no_alert() {
    let mut fx = Fx::new();
    turn(&mut fx, 1);
    fx.envelope("item 2");
    let before = context::size(&fx.store, fx.store.head().unwrap(), &fx.def).unwrap();
    let started = start(&mut fx.store, CompactionReason::Operator).unwrap();
    model(&mut fx, &fork_source(started), said("<handoff>h</handoff>"));
    let Plan::Complete(done) = plan(&fx.store, started, &fx.def, &Zone::utc()).unwrap() else {
        panic!("complete")
    };
    let head = finish(&mut fx, done);
    assert_eq!(head.alerts, []);
    let after = after_compaction(&fx.store, head.head.unwrap(), &fx.def).unwrap();
    assert!(after < fx.def.compaction.compact_at);
    // The completion records both sizes: the fork's own steps do not count.
    let (_, c) = context::completed_at(&fx.store, head.head.unwrap()).unwrap().unwrap();
    assert_eq!(c.tokens, Some(CompactionTokens { before, after }));
    assert!(before > 0, "the envelope after the last model step counts");
}
