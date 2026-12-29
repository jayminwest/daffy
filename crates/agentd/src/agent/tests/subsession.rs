//! `agentd subsession` (`core/children.md`, "Subsession"): a log made
//! from the job file, the loop on it to the first `GoIdle`, the result
//! file, permit in a subsession, and compaction as the parent's (A15).

use std::path::PathBuf;
use std::sync::Arc;

use daffy_core::children::{self, ChildContext, End, Outcome as ChildOutcome, Spawn};
use daffy_core::log::payloads::{AlertCode, CompactionReason, Outcome};
use daffy_core::log::{EventKind, Store};
use daffy_core::provider::{Provider, StopReason};
use daffy_core::{Seq, context};
use serde_json::json;

use super::compaction::{Recorder, handoff};
use super::{Harness, Watching, calls, done, events, faux, reply};
use crate::agent::Agent;
use crate::channels::cli::Control;
use crate::definition::{self, FILE};
use crate::exit::{self, Exit};
use crate::startup::DB;
use crate::subsession::{self, JOB, Job, RESULT};

const TASK: &str = "count the files";

/// A parent made by `agentd init` from the harness's definition plus
/// `extra`, and the data directory of its subsession 12 with its job file.
fn parent(extra: &str) -> (Harness, PathBuf) {
    let h = Harness::new(extra);
    let text = std::fs::read_to_string(h.data().join(FILE)).unwrap();
    let def = definition::resolve(&text, &h.env()).unwrap().def;
    let store = Store::open(&h.data().join(DB), h.clock()).unwrap();
    let spawn = Spawn {
        parent: "a",
        step_id: Seq(12),
        task: TASK,
        context: ChildContext::Fresh,
        model: "m",
        reasoning: None,
    };
    let seed = children::seed(&store, &def, &spawn, None).unwrap().0;
    let tools = children::tools_for(&def, None).unwrap();
    let job = Job {
        parent: "a".into(),
        step_id: Seq(12),
        task: TASK.into(),
        context: ChildContext::Fresh,
        definition: text,
        tools,
        worktree: None,
        seed,
        env: String::new(),
    };
    let dir = h.data().join("sub").join("12");
    std::fs::create_dir_all(&dir).unwrap();
    job.write(&dir).unwrap();
    (h, dir)
}

/// `agentd subsession --data <dir>`: the log, then `start()`.
fn start(h: &Harness, dir: &PathBuf, provider: &Arc<dyn Provider>) -> Result<Agent, Exit> {
    let prepared = subsession::create(dir, &h.clock(), &h.env())?;
    h.try_start_with(provider, |o| {
        o.data.clone_from(dir);
        o.subsession = Some(prepared.clone());
    })
}

fn result(dir: &std::path::Path) -> ChildOutcome {
    serde_json::from_slice(&std::fs::read(dir.join(RESULT)).unwrap()).unwrap()
}

// core/children.md, "Subsession": Run and End.
#[tokio::test(flavor = "multi_thread")]
async fn a_subsession_runs_its_task_to_the_first_go_idle_and_writes_its_result() {
    let (h, dir) = parent("");
    let rec = Recorder::new(vec![done()]);
    let p: Arc<dyn Provider> = rec.clone();
    let mut agent = start(&h, &dir, &p).unwrap();
    assert_eq!(agent.store().agent().unwrap().name, "a/sub-12");
    agent.run().await.unwrap();
    let out = result(&dir);
    let step = Seq(events(&agent).iter().rev().find_map(|e| e.step_id).unwrap().get());
    assert_eq!(out.end, End::Done { result: "done".into(), step });
    assert_eq!((out.steps, out.model.as_str(), out.worktree), (1, "m", None));
    let [req] = rec.requests().try_into().unwrap();
    let role = children::role_block(&spawn_of(), 8000);
    let first = &req.messages[0].content;
    assert_eq!(first[0]["text"], role, "the seed's role block, then the task");
    assert!(first[1]["text"].as_str().unwrap().contains(TASK), "{first:?}");
    let items = events(&agent).iter().filter(|e| e.kind.name() == "inbox_received").count();
    assert_eq!(items, 1, "the task is the only item");
}

fn spawn_of() -> Spawn<'static> {
    Spawn {
        parent: "a",
        step_id: Seq(12),
        task: TASK,
        context: ChildContext::Fresh,
        model: "m",
        reasoning: None,
    }
}

// core/children.md, Tests: a data directory with a log exits 3.
#[tokio::test(flavor = "multi_thread")]
async fn a_directory_with_a_log_is_not_resumable() {
    let (h, dir) = parent("");
    drop(start(&h, &dir, &faux(vec![])).unwrap());
    let e = subsession::create(&dir, &h.clock(), &h.env()).unwrap_err();
    assert_eq!(e.code, exit::NOT_FOUND, "{e:?}");
    assert!(e.error.contains("not resumable"), "{e:?}");
    std::fs::remove_file(dir.join(JOB)).unwrap();
    let fresh = h.data().join("sub").join("13");
    std::fs::create_dir_all(&fresh).unwrap();
    let e = subsession::create(&fresh, &h.clock(), &h.env()).unwrap_err();
    assert_eq!(e.code, exit::NOT_FOUND, "no job file: {e:?}");
    assert!(!fresh.join(DB).exists());
}

// core/children.md, "Lost": a kill while `agentd subsession` makes its
// log leaves no log or a whole one, never one with no task.
#[test]
fn a_subsession_builds_its_log_beside_agent_db_and_leaves_no_part() {
    let (h, dir) = parent("");
    let db = dir.join(DB);
    let part = dir.join(format!("{DB}.new"));
    // What a kill of an earlier make left: a part with no schema.
    rusqlite::Connection::open(&part).unwrap().pragma_update(None, "journal_mode", "WAL").unwrap();
    let watching = Watching::new(h.clock(), &db);
    let clock: Arc<dyn daffy_core::Clock> = watching.clone();
    subsession::create(&dir, &clock, &h.env()).unwrap_or_else(|e| panic!("{e:?}"));
    watching.never_seen(1);
    for left in ["", "-wal", "-shm"] {
        let path = format!("{}{left}", part.display());
        assert!(!std::path::Path::new(&path).exists(), "{path} is left");
    }
    let store = Store::open(&db, h.clock()).unwrap();
    let agent = store.agent().unwrap();
    assert_eq!((agent.name.as_str(), agent.parent.as_deref()), ("a/sub-12", Some("a")));
    let kinds: Vec<_> = store.read(..).unwrap().iter().map(|e| e.kind.name()).collect();
    assert_eq!(kinds, ["subsession_seeded", "state_changed", "inbox_received", "wake_decided"]);
}

// core/children.md, "Permit": a subsession starts nothing and reports
// through its result.
#[tokio::test(flavor = "multi_thread")]
async fn a_subsession_cannot_send_or_set_a_timer() {
    let (h, dir) = parent("");
    let call = calls(&[
        ("t1", "send", json!({"to": "cli", "text": "hi"})),
        ("t2", "set_timer", json!({"at": "1h", "note": "later"})),
    ]);
    let mut agent = start(&h, &dir, &faux(vec![call, done()])).unwrap();
    agent.run().await.unwrap();
    let refused: Vec<String> = events(&agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::StepCompleted(c) if c.outcome == Outcome::Revoked => Some(format!("{c:?}")),
            _ => None,
        })
        .collect();
    assert_eq!(refused.len(), 2, "{refused:?}");
    assert!(refused[0].contains("a subsession reports through its result"), "{refused:?}");
    assert!(refused[1].contains("it ends with its task"), "{refused:?}");
    assert!(matches!(result(&dir).end, End::Done { .. }));
}

// core/children.md, "Result item": a pause by Agentd fails it.
#[tokio::test(flavor = "multi_thread")]
async fn a_subsession_paused_by_agentd_fails_with_the_reason() {
    let (h, dir) = parent("[limits]\nturn_steps = 2\n");
    let read = calls(&[("t1", "read", json!({"path": "f.txt"}))]);
    let mut agent = start(&h, &dir, &faux(vec![read])).unwrap();
    agent.run().await.unwrap();
    let End::Failed { reason, last_step } = result(&dir).end else { panic!("{:?}", result(&dir)) };
    assert!(reason.contains("limits.turn_steps is 2"), "{reason}");
    assert!(last_step.is_some());
}

// core/children.md, "End": a turn that ends on the model's own refusal
// fails with the reason, not done with an empty result (daffy-4f8116).
#[tokio::test(flavor = "multi_thread")]
async fn a_subsession_whose_turn_ends_on_a_refusal_fails_and_tells_the_model() {
    let (h, dir) = parent("");
    let refused = reply(json!([]), StopReason::Refusal);
    let mut agent = start(&h, &dir, &faux(vec![refused])).unwrap();
    agent.run().await.unwrap();
    let End::Failed { reason, last_step } = result(&dir).end else { panic!("{:?}", result(&dir)) };
    assert!(reason.contains("the model refused at step"), "{reason}");
    assert!(last_step.is_some());
    let codes: Vec<AlertCode> = events(&agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::AlertRaised(a) => Some(a.code),
            _ => None,
        })
        .collect();
    assert_eq!(codes, [AlertCode::ModelRefused]);
    let told: Vec<String> = events(&agent)
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::InboxReceived(i) if i.source.as_str() == "system" => Some(i.body),
            _ => None,
        })
        .collect();
    assert!(
        told.iter().any(|b| b == "your last response stopped at refusal, and nothing was sent."),
        "{told:?}"
    );
}

// A15: a subsession compacts as its parent does, and keeps its task.
#[tokio::test(flavor = "multi_thread")]
async fn a_subsession_compacts_and_its_identity_keeps_the_task() {
    let (h, dir) = parent("");
    let rec = Recorder::new(vec![handoff("<handoff>count them</handoff>"), done()]);
    let p: Arc<dyn Provider> = rec.clone();
    let mut agent = start(&h, &dir, &p).unwrap();
    let seeded = agent.store().head().unwrap();
    agent.shared().compact(false, "").unwrap();
    agent.run().await.unwrap();
    let completed = events(&agent).into_iter().find_map(|e| match e.kind {
        EventKind::CompactionCompleted(c) => Some(c),
        _ => None,
    });
    let completed = completed.expect("a compaction");
    let started = events(&agent).into_iter().find_map(|e| match e.kind {
        EventKind::CompactionStarted(s) => Some(s),
        _ => None,
    });
    assert_eq!(started.map(|s| (s.reason, s.old_head)), Some((CompactionReason::Operator, seeded)));
    assert!(completed.prefix.identity.contains("Your only task: count the files"));
    let reqs = rec.requests();
    assert_eq!(reqs.len(), 2);
    let store = agent.store();
    let after = context::start_at(&store, store.head().unwrap()).unwrap();
    assert!(matches!(after, context::Start::Compacted { .. }), "{after:?}");
    assert!(matches!(result(&dir).end, End::Done { .. }));
}
