//! `fleetd/supervision.md`, "Child status" (M7): each child of an agent,
//! from real replicas under fleetd's data directory and `model_calls`.

use std::collections::BTreeMap;

use serde_json::json;

use super::*;
use crate::children::{ChildContext, ChildPath, Kind};
use crate::fleet::supervision::children::{
    Ended, Log, Started, Subagent, children, last_step, list, read, running,
};
use crate::fleet::supervision::status::usage;
use crate::log::Source;
use crate::log::payloads::{
    DefinitionLoaded, InboxItem, ModelId, SubagentEnded, SubagentStarted, SubsessionStarted,
};

fn path(p: &str) -> ChildPath {
    ChildPath::parse(p).unwrap()
}

fn log(f: &Fx, p: &str) -> Store {
    let file = f.dir.path().join(format!("{}.agent.db", p.replace('/', "-")));
    let c: Arc<dyn Clock> = f.clock.clone();
    match path(p).parent() {
        Some(parent) => Store::create_child(&file, p, &parent.to_string(), c).unwrap(),
        None => Store::create(&file, p, c).unwrap(),
    }
}

fn append(f: &Fx, store: &mut Store, kind: EventKind) {
    f.clock.advance(Duration::from_secs(1));
    store.append(NewEvent::new(kind)).unwrap();
}

fn started(step_id: u64, context: ChildContext) -> EventKind {
    EventKind::SubsessionStarted(SubsessionStarted {
        step_id: Seq(step_id),
        context,
        model: ModelId("cheap".into()),
        tools: vec!["read".into()],
        worktree: (context == ChildContext::Fresh)
            .then(|| format!("/w/.daffy/worktrees/sub-{step_id}")),
        unit: format!("daffy-sub-{step_id}"),
    })
}

fn ended(step_id: u64, status: &str, at: i64) -> EventKind {
    EventKind::InboxReceived(InboxItem {
        source: Source::new(format!("subsession:{step_id}")),
        sender: None,
        sent_at: Timestamp(at),
        dedupe_key: format!("subsession:{step_id}"),
        body: "result".into(),
        meta: json!({"step_id": step_id, "status": status, "ended_at": at}),
        ambient: false,
    })
}

/// Pushes all of `store` to its replica under `f.dir`.
fn replicate_child(f: &Fx, store: &Store, p: &str) {
    let file = crate::replica::file(f.dir.path(), p);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut replica = Replica::create(&file, 1, f.clock.clone()).unwrap();
    replica.accept(p, &batch(store, &After::start(), 1 << 20).unwrap()).unwrap();
}

fn call(f: &Fx, agent: &str, cost: i64) {
    call_at(f, agent, cost, 0);
}

fn call_at(f: &Fx, agent: &str, cost: i64, at: i64) {
    f.db.db()
        .execute(
            "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash, bytes,
                                      cost_micros)
             VALUES (?1, 1, ?3, 'm', 'h', 1, ?2)",
            rusqlite::params![agent, cost, at],
        )
        .unwrap();
}

/// A call of `agent` at `at` that the upstream `served` answered.
fn served(f: &Fx, agent: &str, served: &str, at: i64) {
    f.db.db()
        .execute(
            "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash, bytes,
                                      upstream)
             VALUES (?1, 1, ?3, 'm', 'h', 1, ?2)",
            rusqlite::params![agent, served, at],
        )
        .unwrap();
}

#[test]
fn list_reads_each_child_from_the_replicas_at_every_depth() {
    let mut f = fx(&["pm"]);
    f.db.migrate(&[BASE, definitions::SCHEMA, SCHEMA, crate::proxy::SCHEMA]).unwrap();
    let mut pm = log(&f, "pm");
    append(&f, &mut pm, started(3, ChildContext::Fresh));
    let lead = SubagentStarted { name: "lead".into(), definition: "1".into() };
    append(&f, &mut pm, EventKind::SubagentStarted(lead));
    append(&f, &mut pm, started(5, ChildContext::Fork));
    append(&f, &mut pm, ended(3, "failed", 9_000));
    let gone = SubagentStarted { name: "old".into(), definition: "1".into() };
    append(&f, &mut pm, EventKind::SubagentStarted(gone));
    let end = SubagentEnded { name: "old".into(), reason: "done".into() };
    append(&f, &mut pm, EventKind::SubagentEnded(end));
    replicate_child(&f, &pm, "pm");

    let mut lead = log(&f, "pm/lead");
    let text =
        "name = \"pm/lead\"\nidentity = \"i\"\nmodel = \"cheap\"\nprovider.upstream = \"x\"\n";
    let loaded = DefinitionLoaded { version: "1".into(), text: text.into() };
    append(&f, &mut lead, EventKind::DefinitionLoaded(loaded));
    append(&f, &mut lead, started(2, ChildContext::Fresh));
    let paused = AgentPaused { by: PauseBy::Operator, reason: "r".into() };
    append(&f, &mut lead, EventKind::AgentPaused(paused));
    replicate_child(&f, &lead, "pm/lead");
    replicate_child(&f, &log(&f, "pm/sub-3"), "pm/sub-3");

    call(&f, "pm", 1);
    call(&f, "pm/lead", 10);
    call(&f, "pm/lead/sub-2", 100);
    call(&f, "pm/sub-3", 1_000);
    call(&f, "pm/sub-30", 10_000);

    let rows = list(f.dir.path(), f.db.db(), &name("pm"), None).unwrap();
    let got: Vec<_> = rows
        .iter()
        .map(|c| (c.path.to_string(), c.kind, c.status.as_str(), c.model.as_deref(), c.cost_micros))
        .collect();
    assert_eq!(
        got,
        [
            ("pm/sub-5".into(), Kind::Subsession, "running", Some("cheap"), 0),
            ("pm/lead".into(), Kind::Subagent, "paused", Some("cheap"), 110),
            ("pm/lead/sub-2".into(), Kind::Subsession, "running", Some("cheap"), 100),
            ("pm/old".into(), Kind::Subagent, "ended", None, 0),
            ("pm/sub-3".into(), Kind::Subsession, "failed", Some("cheap"), 1_000),
        ]
    );
    assert_eq!(rows[0].context, Some(ChildContext::Fork));
    assert_eq!(rows[1].context, None);
    assert_eq!(rows[4].ended_at, Some(Timestamp(9_000)));
    assert_eq!(rows[4].worktree.as_deref(), Some("/w/.daffy/worktrees/sub-3"));
    assert_eq!((rows[0].worktree.as_deref(), rows[1].worktree.as_deref()), (None, None));
    assert!(list(f.dir.path(), f.db.db(), &name("qa"), None).unwrap().is_empty(), "no replica");
    // Running: pm/sub-5, pm/lead and pm/lead/sub-2.
    assert_eq!(running(f.dir.path(), &name("pm")).unwrap(), 3);
    assert_eq!(running(f.dir.path(), &name("qa")).unwrap(), 0);

    // `since` leaves out the calls that started before it.
    call_at(&f, "pm/sub-5", 7, 5_000);
    let late = list(f.dir.path(), f.db.db(), &name("pm"), Some(Timestamp(4_000))).unwrap();
    let costs: Vec<_> = late.iter().map(|c| (c.path.to_string(), c.cost_micros)).collect();
    assert_eq!(costs[0], ("pm/sub-5".into(), 7));
    assert!(costs[1..].iter().all(|(_, c)| *c == 0), "{costs:?}");
}

#[test]
fn list_carries_the_latest_upstream_of_each_child_after_since() {
    let mut f = fx(&["pm"]);
    f.db.migrate(&[BASE, definitions::SCHEMA, SCHEMA, crate::proxy::SCHEMA]).unwrap();
    let mut pm = log(&f, "pm");
    let lead = SubagentStarted { name: "lead".into(), definition: "1".into() };
    append(&f, &mut pm, EventKind::SubagentStarted(lead));
    append(&f, &mut pm, started(5, ChildContext::Fork));
    replicate_child(&f, &pm, "pm");

    call(&f, "pm/sub-5", 10);
    served(&f, "pm/lead", "Anthropic", 3_000);
    served(&f, "pm/lead", "Bedrock", 2_000);

    let rows = list(f.dir.path(), f.db.db(), &name("pm"), None).unwrap();
    assert_eq!(rows[0].path.to_string(), "pm/sub-5");
    assert_eq!(rows[1].path.to_string(), "pm/lead");
    assert_eq!(rows[1].upstream.as_deref(), Some("Anthropic"));
    assert!(rows[0].upstream.is_none());
    assert!(serde_json::to_value(&rows[0]).unwrap().get("upstream").is_none());

    let late = list(f.dir.path(), f.db.db(), &name("pm"), Some(Timestamp(4_000))).unwrap();
    assert!(late.iter().all(|c| c.upstream.is_none()));
}

#[test]
fn an_agents_usage_includes_its_descendants_and_no_other_agent() {
    let mut f = fx(&["pm"]);
    f.db.migrate(&[BASE, definitions::SCHEMA, SCHEMA, crate::proxy::SCHEMA]).unwrap();
    let now = f.clock.now().as_millis();
    for (agent, cost) in [("pm", 1), ("pm/lead", 10), ("pm/sub-4", 100), ("pm2", 1_000)] {
        call_at(&f, agent, cost, now);
    }
    let u = usage(f.db.db(), "pm", f.clock.now()).unwrap();
    assert_eq!((u.calls, u.cost_micros), (3, 111));
    assert_eq!(usage(f.db.db(), "pm/lead", f.clock.now()).unwrap().cost_micros, 10);
}

/// A tool step of `source`, started and completed: its step id.
fn step(store: &mut Store, source: &str) -> (Seq, Seq) {
    use crate::log::StepLink;
    use crate::log::payloads::{
        EffectPolicy, Outcome, OutputBody, StepCompleted, StepKind, StepOutput, StepStarted,
        ToolCall, ToolOutput,
    };
    let call = ToolCall { model_step: Seq(1), tool_use_id: "tu".into() };
    let started = StepStarted {
        kind: StepKind::Tool { name: "read".into(), call },
        input: json!({"path": "/w/a.md"}),
        policy: EffectPolicy::Verify,
        attempt: 1,
    };
    let source = Source::new(source);
    let e = NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This);
    let id = store.append(e.source(source.clone())).unwrap();
    let body = OutputBody::Text { text: "ok".into() };
    let output =
        StepOutput::Tool(ToolOutput { body, is_error: false, view: None, blocked_by: None });
    let done = StepCompleted { outcome: Outcome::Ok, output, duration_ms: 1, verified: false };
    let e = NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(id));
    (id, store.append(e.source(source)).unwrap())
}

#[test]
fn the_last_step_is_the_last_own_completed_step_not_a_forks() {
    let f = fx(&["pm"]);
    let file = |p: &str| crate::replica::file(f.dir.path(), p);
    assert_eq!(last_step(&file("pm/sub-3")).unwrap(), None, "no replica");
    replicate_child(&f, &log(&f, "pm/sub-9"), "pm/sub-9");
    assert_eq!(last_step(&file("pm/sub-9")).unwrap(), None, "no step completed");
    let mut sub = log(&f, "pm/sub-3");
    step(&mut sub, "agentd");
    let own = step(&mut sub, "agentd");
    step(&mut sub, &format!("{}1", crate::context::FORK_SOURCE));
    replicate_child(&f, &sub, "pm/sub-3");
    assert_eq!(last_step(&file("pm/sub-3")).unwrap(), Some(own));
}

#[test]
fn read_of_a_missing_file_is_an_empty_log() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(read(&dir.path().join("none.db")).unwrap(), Log::default());
}

#[test]
fn children_counts_steps_and_names_a_subagent_working_or_idle() {
    let at = |ms| Timestamp(ms);
    let pm = Log {
        subsessions: vec![Started {
            step_id: Seq(4),
            ts: at(10),
            context: ChildContext::Fresh,
            model: "m".into(),
            worktree: None,
        }],
        items: BTreeMap::from([(
            Seq(4),
            Ended { status: "done".into(), at: at(20), seq: Seq(21) },
        )]),
        subagents: vec![
            Subagent { name: "a".into(), started_at: at(1), ended_at: None },
            Subagent { name: "b".into(), started_at: at(2), ended_at: None },
        ],
        ..Log::default()
    };
    let busy = Log { working: true, steps: 7, ..Log::default() };
    let logs = BTreeMap::from([
        (path("pm"), pm),
        (path("pm/a"), busy),
        (path("pm/sub-4"), Log { steps: 3, ..Log::default() }),
    ]);
    let rows = children(&name("pm"), &logs, &|p| u64::try_from(p.to_string().len()).unwrap());
    let got: Vec<_> = rows
        .iter()
        .map(|c| (c.path.to_string(), c.status.as_str(), c.steps, c.cost_micros))
        .collect();
    assert_eq!(
        got,
        [
            ("pm/b".into(), "idle", 0, 4),
            ("pm/a".into(), "working", 7, 4),
            ("pm/sub-4".into(), "done", 3, 8),
        ]
    );
    assert_eq!(children(&name("qa"), &logs, &|_| 0), []);
}

/// `command_to` `p` by the operator, with reason `check`.
fn to(f: &mut Fx, p: &str, op: OperatorOp) -> Result<u64, SupError> {
    let dir = f.dir.path().to_owned();
    command_to(&mut f.db, &dir, &path(p), op, &Actor::Operator, "check")
}

/// A fleet with agent `pm` whose replica shows subagent `verifier`
/// running and subagent `old` ended.
fn pm_with_subagents() -> Fx {
    let f = fx(&["pm"]);
    let mut pm = log(&f, "pm");
    for n in ["verifier", "old"] {
        let s = SubagentStarted { name: n.into(), definition: "1".into() };
        append(&f, &mut pm, EventKind::SubagentStarted(s));
    }
    let end = SubagentEnded { name: "old".into(), reason: "done".into() };
    append(&f, &mut pm, EventKind::SubagentEnded(end));
    replicate_child(&f, &pm, "pm");
    f
}

// fleetd/supervision.md, "Tests": commands to a subagent (daffy-acac).
#[test]
fn a_command_to_a_running_subagent_is_queued_for_its_path_only() {
    let mut f = pm_with_subagents();
    let id = to(&mut f, "pm/verifier", OperatorOp::Pause).unwrap();
    let cmds = pending(f.db.db(), "pm/verifier", 0).unwrap();
    let got = (cmds[0].id, cmds[0].agent.as_deref(), cmds[0].by.as_str());
    assert_eq!(got, (id, Some("pm/verifier"), "operator"));
    assert_eq!(cmds[0].reason, "operator: check");
    assert!(pending(f.db.db(), "pm", 0).unwrap().is_empty(), "not the parent's");
    assert!(ack(&mut f.db, "pm/verifier", id, Seq(4)).unwrap());
    assert!(!ack(&mut f.db, "pm", id, Seq(4)).unwrap(), "the parent cannot ack it");
}

#[test]
fn a_command_to_an_ended_unknown_or_subsession_path_is_refused() {
    let mut f = pm_with_subagents();
    let e = to(&mut f, "pm/old", OperatorOp::Pause).unwrap_err();
    assert_eq!((e.to_string().as_str(), e.code()), ("pm/old ended", "not_found"));
    assert_eq!(e.hint().unwrap(), "see 'daffy fleet children pm'");
    let e = to(&mut f, "pm/nobody", OperatorOp::Pause).unwrap_err();
    assert_eq!(e.to_string(), "pm has no subagent nobody");
    let e = to(&mut f, "pm/sub-3", OperatorOp::Pause).unwrap_err();
    assert!(matches!(e, SupError::Subsession { .. }), "{e}");
    assert_eq!(e.code(), "invalid");
    assert_eq!(to(&mut f, "qa/verifier", OperatorOp::Pause).unwrap_err().code(), "not_found");
}

#[test]
fn a_subagents_resume_follows_its_agents_hold_and_the_agents_path_is_command() {
    let mut f = pm_with_subagents();
    hold(&mut f.db, &name("pm"), &Actor::Operator, "wedged").unwrap();
    let e = to(&mut f, "pm/verifier", OperatorOp::Resume).unwrap_err();
    assert_eq!(e.to_string(), "pm is held: wedged");
    assert!(pending(f.db.db(), "pm/verifier", 0).unwrap().is_empty(), "nothing queued");
    // The agent's own path is `command`.
    to(&mut f, "pm", OperatorOp::Compact).unwrap();
    let ops: Vec<String> = pending(f.db.db(), "pm", 0).unwrap().into_iter().map(|c| c.op).collect();
    assert_eq!(ops, ["pause", "compact"]);
}
