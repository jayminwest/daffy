//! `queue` and `runner`: a run from its trigger to its end, on a real
//! fleet.db (`fleetd/procedures.md`, "Run lifecycle", "Lost passes").

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::runner::{self, Freed, Reported};
use super::*;
use crate::fleet::{Actor, AgentName, BASE, DB, FleetDb, definitions};
use crate::procedure::journal::{CallKind, Outcome, RunId, call_hash};
use crate::procedure::passes::{self, End};
use crate::procedure::runs;
use crate::procedure::wire::{CallDone, Report, RunEnd};
use crate::{Clock, FakeClock, Seq};

const PM_DEF: &str =
    "name = \"pm\"\nidentity = \"you plan\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";

pub(super) struct T {
    pub(super) db: FleetDb,
    pub(super) clock: Arc<FakeClock>,
    _dir: tempfile::TempDir,
}

pub(super) fn fleet(extra: &str) -> T {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let mut db = FleetDb::open(&dir.path().join(DB), dyn_clock).unwrap();
    db.migrate(&[BASE, definitions::SCHEMA, SCHEMA, runs::SCHEMA, passes::SCHEMA]).unwrap();
    db.migrate(&[caps::SCHEMA]).unwrap();
    definitions::add(&mut db, AgentName::parse("pm").unwrap(), PM_DEF, "operator", "").unwrap();
    let text = format!(
        "export const meta = {{ name: \"nightly\", {extra} }};\n\
         export default async function (input) {{ return 1; }}\n"
    );
    add(&mut db, "nightly", &text, &Actor::Operator, "", &Rules::default()).unwrap();
    T { db, clock, _dir: dir }
}

pub(super) fn start(depth: u32) -> Start<'static> {
    Start {
        procedure: "nightly",
        trigger: "manual",
        actor: &Actor::Operator,
        input: json!({ "args": {} }),
        depth,
        seed: [7; 32],
    }
}

pub(super) fn status(db: &FleetDb, run: RunId) -> (String, Option<String>, u32) {
    db.db()
        .query_row(
            "SELECT status, error_code, epoch FROM runs WHERE id = ?1",
            [run.0.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
}

pub(super) fn kinds(db: &FleetDb) -> Vec<String> {
    db.events(Seq(0), 100).unwrap().into_iter().map(|e| e.kind).collect()
}

/// A queued run with its first pass's VM, as the dispatch leaves it.
pub(super) fn dispatched(t: &mut T) -> (RunId, u32) {
    let run = queue(&mut t.db, &start(0), 4).unwrap();
    let pass = pass_of(t, run);
    assert!(starting(&mut t.db, run, pass).unwrap());
    (run, pass)
}

pub(super) fn pass_of(t: &mut T, run: RunId) -> u32 {
    let epoch = status(&t.db, run).2;
    let tx = |db: &mut FleetDb| -> Result<u32, crate::fleet::FleetError> {
        db.transaction(|tx| Ok(passes::start(tx, run, epoch, "f", 8)?.unwrap().pass))
    };
    tx(&mut t.db).unwrap()
}

pub(super) fn report(kind: CallKind, name: &str, args: Value) -> Report {
    Report { kind, name: name.into(), args_hash: call_hash(kind, name, &args), args }
}

#[test]
fn a_trigger_queues_a_run_or_is_refused_with_a_code_and_a_row() {
    let mut t = fleet("limits: { queue_max: 1 }");
    let run = queue(&mut t.db, &start(0), 4).unwrap();
    assert_eq!(run, RunId(1));
    let code = |t: &mut T, s: &Start<'_>| queue(&mut t.db, s, 4).unwrap_err().code();
    assert_eq!(code(&mut t, &start(0)), "queue_full");
    assert_eq!(startable(t.db.db()).unwrap(), [(run, 1)]);
    let pass = pass_of(&mut t, run);
    assert!(starting(&mut t.db, run, pass).unwrap());
    assert_eq!(code(&mut t, &start(4)), "too_deep");
    assert_eq!(code(&mut t, &Start { procedure: "weekly", ..start(0) }), "not_found");
    set_enabled(&mut t.db, "nightly", false, &Actor::Operator).unwrap();
    assert_eq!(code(&mut t, &start(0)), "disabled");
    t.db.db().execute("UPDATE fleet_state SET kill_switch = 1", []).unwrap();
    assert_eq!(code(&mut t, &start(0)), "kill_switch");
    let k = kinds(&t.db);
    assert_eq!(k.iter().filter(|k| *k == "run_queued").count(), 1);
    assert_eq!(k.iter().filter(|k| *k == "run_refused").count(), 5);
    let input = manual_input(&Actor::Operator, crate::Timestamp(0), &json!({ "a": 1 }));
    assert_eq!(
        input["trigger"],
        json!({ "kind": "manual", "by": "operator", "at": "1970-01-01T00:00:00Z" })
    );
}

#[test]
fn a_pass_takes_its_run_reports_its_calls_and_ends_it() {
    let mut t = fleet("");
    let (run, pass) = dispatched(&mut t);
    let info = runner::take(&mut t.db, run, pass, 5_000).unwrap();
    assert_eq!((info.run, info.pass, info.epoch, info.heartbeat_ms), (1, 1, 1, 5_000));
    assert_eq!(info.seed, "07".repeat(32));
    assert_eq!(status(&t.db, run).0, "running");
    runner::beat(&mut t.db, run, pass, "quickjs").unwrap();
    let agent = report(CallKind::Agent, "agent", json!({ "prompt": "hi", "definition": "pm" }));
    let Reported::Decided(d) = runner::report(&mut t.db, run, pass, 1, &agent).unwrap() else {
        panic!("failed")
    };
    assert_eq!((d.decision.as_str(), d.tries, d.prompt.as_deref()), ("run", Some(1), Some("hi")));
    assert!(d.definition.unwrap().contains("name = \"run-1/c1-1\""));
    call_answers(&mut t, run, pass);
    let end = RunEnd::Ok { ok: true, result: json!({ "n": 1 }) };
    let freed = runner::end(&mut t.db, run, pass, &end, 1_000).unwrap();
    assert_eq!(freed, [Freed { run, pass, vm: "f-r1-pass1".into() }]);
    assert_eq!(status(&t.db, run).0, "succeeded");
    let r = super::run(t.db.db(), 1).unwrap();
    assert_eq!(r.result, Some(json!({ "n": 1 })));
    assert!(kinds(&t.db).contains(&"run_ended".to_owned()));
    // Every pass of an ended run is told so.
    let e = runner::take(&mut t.db, run, pass, 5_000).unwrap_err();
    assert_eq!(e.code(), "run_ended");
}

/// A value over `max_result` is stored `bad_value`, and a repeat of a done
/// call answers the same; an unknown base agent is `bad_args` at once.
fn call_answers(t: &mut T, run: RunId, pass: u32) {
    let done = CallDone { outcome: Outcome::Ok, result: Some(json!("x".repeat(100))) };
    runner::call_done(&mut t.db, run, pass, 1, &done, 50).unwrap();
    let again = runner::call_done(&mut t.db, run, pass, 1, &done, 50).unwrap();
    let journal = runs::journal(t.db.db(), run, 1).unwrap();
    let first = journal[0].done.as_ref().unwrap();
    assert_eq!(again.ended_at, first.ended_at, "a repeat answers the same");
    assert!(matches!(&first.outcome, Outcome::Error { code, .. } if code == "bad_value"));
    let none = report(CallKind::Agent, "agent", json!({ "prompt": "p", "definition": "nobody" }));
    let Reported::Decided(d) = runner::report(&mut t.db, run, pass, 2, &none).unwrap() else {
        panic!("failed")
    };
    assert_eq!(d.decision, "answer");
    assert!(matches!(d.done.unwrap().outcome, Outcome::Error { code, .. } if code == "bad_args"));
}

#[test]
fn only_the_current_pass_is_answered() {
    let mut t = fleet("");
    let (run, pass) = dispatched(&mut t);
    assert_eq!(runner::take(&mut t.db, run, pass + 1, 1).unwrap_err().code(), "stale_pass");
    assert_eq!(runner::take(&mut t.db, RunId(9), 1, 1).unwrap_err().code(), "stale_pass");
    runner::lose(&mut t.db, run, pass, End::Lost, "gone").unwrap();
    assert_eq!(runner::take(&mut t.db, run, pass, 1).unwrap_err().code(), "stale_pass");
}

#[test]
fn a_changed_call_fails_the_run_diverged() {
    let mut t = fleet("");
    let (run, pass) = dispatched(&mut t);
    runner::take(&mut t.db, run, pass, 1).unwrap();
    let step = report(CallKind::Step, "a", json!(null));
    runner::report(&mut t.db, run, pass, 1, &step).unwrap();
    runner::lose(&mut t.db, run, pass, End::Lost, "gone").unwrap();
    assert_eq!(status(&t.db, run), ("queued".into(), None, 1), "resume: the same epoch");
    let pass = pass_of(&mut t, run);
    runner::take(&mut t.db, run, pass, 1).unwrap();
    let other = report(CallKind::Step, "b", json!(null));
    let Reported::Failed { code, freed, .. } =
        runner::report(&mut t.db, run, pass, 1, &other).unwrap()
    else {
        panic!("decided")
    };
    assert_eq!((code, freed.len()), ("diverged", 1));
    assert_eq!(status(&t.db, run), ("failed".into(), Some("journal_diverged".into()), 1));
}

#[test]
fn lost_passes_requeue_until_max_passes_then_fail() {
    let mut t = fleet("limits: { max_passes: 2 }, on_lost: \"restart\"");
    let (run, pass) = dispatched(&mut t);
    // No call ran: queued again in the same epoch, whatever on_lost says.
    runner::lose(&mut t.db, run, pass, End::VmFailed, "no boot").unwrap();
    assert_eq!(status(&t.db, run), ("queued".into(), None, 1));
    let pass = pass_of(&mut t, run);
    runner::take(&mut t.db, run, pass, 1).unwrap();
    runner::report(&mut t.db, run, pass, 1, &report(CallKind::Step, "a", json!(1))).unwrap();
    runner::lose(&mut t.db, run, pass, End::Lost, "no heartbeat").unwrap();
    assert_eq!(status(&t.db, run), ("failed".into(), Some("lost".into()), 1));
}

#[test]
fn restart_takes_a_new_epoch_and_fail_fails() {
    let mut t = fleet("on_lost: \"restart\"");
    let (run, pass) = dispatched(&mut t);
    runner::take(&mut t.db, run, pass, 1).unwrap();
    runner::report(&mut t.db, run, pass, 1, &report(CallKind::Step, "a", json!(1))).unwrap();
    runner::lose(&mut t.db, run, pass, End::Lost, "gone").unwrap();
    assert_eq!(status(&t.db, run), ("queued".into(), None, 2));
    // Epoch 2's agent call 1 has a path of its own: epoch 1's log stays.
    let pass = pass_of(&mut t, run);
    runner::take(&mut t.db, run, pass, 1).unwrap();
    let agent = report(CallKind::Agent, "agent", json!({ "prompt": "hi", "definition": "pm" }));
    let Reported::Decided(d) = runner::report(&mut t.db, run, pass, 1, &agent).unwrap() else {
        panic!("failed")
    };
    assert!(d.definition.unwrap().contains("name = \"run-1/e2-c1-1\""));
    let mut t = fleet("on_lost: \"fail\"");
    let (run, pass) = dispatched(&mut t);
    runner::take(&mut t.db, run, pass, 1).unwrap();
    runner::report(&mut t.db, run, pass, 1, &report(CallKind::Step, "a", json!(1))).unwrap();
    runner::lose(&mut t.db, run, pass, End::Lost, "gone").unwrap();
    assert_eq!(status(&t.db, run).1.as_deref(), Some("lost"));
}

#[test]
fn a_run_times_out_and_a_cancel_of_an_ended_run_is_a_conflict() {
    let mut t = fleet("limits: { timeout: \"1m\" }");
    let (run, _) = dispatched(&mut t);
    assert_eq!(runner::time_out(&mut t.db).unwrap(), Vec::<Freed>::new());
    t.clock.advance(Duration::from_secs(60));
    assert_eq!(runner::time_out(&mut t.db).unwrap().len(), 1);
    assert_eq!(status(&t.db, run).1.as_deref(), Some("timeout"));
    let e = runner::cancel(&mut t.db, run, &Actor::Operator, "").unwrap_err();
    assert_eq!(e.code(), "conflict");
    assert_eq!(
        runner::cancel(&mut t.db, RunId(9), &Actor::Operator, "").unwrap_err().code(),
        "not_found"
    );
    let next = queue(&mut t.db, &start(0), 4).unwrap();
    assert_eq!(
        runner::cancel(&mut t.db, next, &Actor::Operator, "stop").unwrap(),
        Vec::<Freed>::new()
    );
    assert_eq!(status(&t.db, next).0, "cancelled");
    assert_eq!(super::run(t.db.db(), next.0).unwrap().error.as_deref(), Some("stop"));
}

#[test]
fn concurrency_holds_a_second_run_until_the_first_ends() {
    let mut t = fleet("");
    let (first, pass) = dispatched(&mut t);
    let second = queue(&mut t.db, &start(0), 4).unwrap();
    assert_eq!(startable(t.db.db()).unwrap(), Vec::<(RunId, u32)>::new());
    runner::end(&mut t.db, first, pass, &RunEnd::Lost { lost: "x".into() }, 9).unwrap();
    // The first is queued again, and older: it goes first.
    assert_eq!(startable(t.db.db()).unwrap(), [(first, 1)]);
    runner::cancel(&mut t.db, first, &Actor::Operator, "").unwrap();
    assert_eq!(startable(t.db.db()).unwrap(), [(second, 1)]);
}
