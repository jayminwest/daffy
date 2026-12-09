use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::fleet::{BASE, DB, FleetDb};
use crate::procedure::journal::CallKind;
use crate::{Clock, FakeClock};

/// Procedure `nightly` in the `procedures` table the runs refer to
/// (`fleet::procedures::SCHEMA` owns it).
const PROCEDURES: Schema = Schema {
    feature: "test_procedures",
    migrations: &["INSERT INTO procedures (name, created_at, created_by)
                   VALUES ('nightly', 0, 'operator');"],
};

struct Fx {
    _dir: tempfile::TempDir,
    db: FleetDb,
    clock: Arc<FakeClock>,
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::new(Timestamp::from_millis(1_000)));
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let mut db = FleetDb::open(&dir.path().join(DB), dyn_clock).unwrap();
    db.migrate(&[BASE, crate::fleet::procedures::SCHEMA, PROCEDURES, SCHEMA]).unwrap();
    Fx { _dir: dir, db, clock }
}

fn new_run(fork_of: Option<(RunId, u32)>) -> NewRun {
    NewRun {
        procedure: "nightly".into(),
        version: 1,
        trigger: if fork_of.is_some() { "fork" } else { "manual" }.into(),
        actor: "operator".into(),
        input: json!({"trigger": {"kind": "manual"}, "args": {}}),
        seed: [7; 32],
        depth: 0,
        fork_of,
    }
}

impl Fx {
    fn run(&mut self, fork_of: Option<(RunId, u32)>) -> RunId {
        self.db.transaction(|tx| Ok(insert(tx, &new_run(fork_of)).unwrap())).unwrap()
    }

    fn report(&mut self, run: RunId, pass: u32, call: &Call) -> Result<Decision> {
        let mut out = None;
        self.db
            .transaction(|tx| {
                out = Some(report(tx, run, 1, pass, call, 200));
                Ok(())
            })
            .unwrap();
        out.unwrap()
    }

    fn complete(
        &mut self,
        run: RunId,
        n: u32,
        outcome: &Outcome,
        result: Option<&Value>,
    ) -> Result<Timestamp> {
        let mut out = None;
        self.db
            .transaction(|tx| {
                out = Some(complete(tx, run, 1, n, outcome, result));
                Ok(())
            })
            .unwrap();
        out.unwrap()
    }

    fn journal(&self, run: RunId) -> Vec<Entry> {
        journal(self.db.db(), run, 1).unwrap()
    }
}

#[test]
fn the_migrations_only_add() {
    assert_eq!(SCHEMA.non_additive(), None);
}

#[test]
fn a_run_is_queued_in_epoch_1_and_an_unknown_one_is_not_found() {
    let mut fx = fx();
    let run = fx.run(None);
    assert_eq!(epoch(fx.db.db(), run).unwrap(), 1);
    let (status, seed): (String, Vec<u8>) = fx
        .db
        .db()
        .query_row("SELECT status, seed FROM runs WHERE id = ?1", [i(run.0)], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((status.as_str(), seed), ("queued", vec![7; 32]));
    let err = epoch(fx.db.db(), RunId(99)).unwrap_err();
    assert_eq!((err.code(), err.to_string()), ("not_found", "no run 99".into()));
}

#[test]
fn a_new_call_commits_started_before_it_runs_and_its_end_is_answered_after() {
    let mut fx = fx();
    let run = fx.run(None);
    let call = Call::new(1, CallKind::Step, "merged", json!({}));
    assert_eq!(fx.report(run, 1, &call).unwrap(), Decision::Run);
    let [entry] = fx.journal(run).try_into().unwrap();
    assert_eq!(
        (entry.state(), entry.pass, entry.tries, entry.started_at),
        ("started", 1, 1, Timestamp::from_millis(1_000))
    );

    fx.clock.advance(Duration::from_secs(2));
    let value = json!([1, 2]);
    let ended = fx.complete(run, 1, &Outcome::Ok, Some(&value)).unwrap();
    assert_eq!(ended, Timestamp::from_millis(3_000));
    let want = Done { outcome: Outcome::Ok, result: Some(value), ended_at: ended };
    assert_eq!(fx.report(run, 2, &call).unwrap(), Decision::Answer(want.clone()));
    assert_eq!(fx.journal(run)[0].done, Some(want));
}

#[test]
fn a_done_call_never_changes() {
    let mut fx = fx();
    let run = fx.run(None);
    let call = Call::new(1, CallKind::Execute, "t", json!({"a": 1}));
    fx.report(run, 1, &call).unwrap();
    fx.complete(run, 1, &Outcome::Ok, Some(&json!(1))).unwrap();
    let before = fx.journal(run);
    let err = fx.complete(run, 1, &Outcome::Ok, Some(&json!(2))).unwrap_err();
    assert_eq!(
        (err.code(), err.to_string()),
        ("conflict", format!("run {run}: call 1 is not started"))
    );
    assert!(matches!(
        fx.complete(run, 2, &Outcome::Ok, None),
        Err(RunError::NotStarted { n: 2, .. })
    ));
    assert_eq!(fx.journal(run), before);
}

#[test]
fn a_started_agent_call_gets_a_new_try_and_an_execute_keeps_its_key() {
    let mut fx = fx();
    let run = fx.run(None);
    let agent = Call::new(1, CallKind::Agent, "review", json!({"prompt": "p"}));
    let exec = Call::new(2, CallKind::Execute, "github.close", json!({"n": 3}));
    fx.report(run, 1, &agent).unwrap();
    fx.complete(run, 1, &Outcome::Ok, Some(&json!({"text": "t"}))).unwrap();
    let agent2 = Call::new(3, CallKind::Agent, "fix", json!({"prompt": "q"}));
    fx.report(run, 1, &exec).unwrap();
    fx.report(run, 1, &agent2).unwrap();
    fx.clock.advance(Duration::from_secs(60));
    assert_eq!(fx.report(run, 2, &exec).unwrap(), Decision::Resend);
    assert_eq!(fx.report(run, 2, &agent2).unwrap(), Decision::RunAgain { tries: 2 });
    let j = fx.journal(run);
    assert_eq!((j[1].pass, j[1].tries, j[1].started_at), (2, 1, Timestamp::from_millis(1_000)));
    assert_eq!((j[2].pass, j[2].tries, j[2].started_at), (2, 2, Timestamp::from_millis(61_000)));
    assert_eq!((j[0].pass, j[0].state()), (1, "done"));
}

#[test]
fn a_call_reported_out_of_order_is_refused() {
    let mut fx = fx();
    let run = fx.run(None);
    let err = fx.report(run, 1, &Call::new(2, CallKind::Step, "s", json!({}))).unwrap_err();
    assert_eq!(
        (err.code(), err.to_string()),
        ("conflict", format!("run {run}: call 2 reported before call 1"))
    );
    assert_eq!(fx.journal(run), []);
}

#[test]
fn a_diverged_or_too_many_call_writes_nothing() {
    let mut fx = fx();
    let run = fx.run(None);
    fx.report(run, 1, &Call::new(1, CallKind::Execute, "a", json!({}))).unwrap();
    let before = fx.journal(run);
    let d = fx.report(run, 2, &Call::new(1, CallKind::Execute, "b", json!({}))).unwrap();
    assert_eq!(d.code(), "diverged");
    let mut out = None;
    fx.db
        .transaction(|tx| {
            out = Some(report(tx, run, 1, 2, &Call::new(2, CallKind::Step, "s", json!({})), 1));
            Ok(())
        })
        .unwrap();
    assert_eq!(out.unwrap().unwrap().code(), "too_many");
    assert_eq!(fx.journal(run), before);
}

#[test]
fn an_error_outcome_keeps_its_code_message_and_detail() {
    let mut fx = fx();
    let run = fx.run(None);
    fx.report(run, 1, &Call::new(1, CallKind::Agent, "a", json!({}))).unwrap();
    let failed = Outcome::Error { code: "bad_args".into(), message: "model: required".into() };
    let detail = json!([{"field": "model"}]);
    fx.complete(run, 1, &failed, Some(&detail)).unwrap();
    let done = fx.journal(run)[0].done.clone().unwrap();
    assert_eq!((done.outcome, done.result), (failed, Some(detail)));
}

fn finished(fx: &mut Fx, calls: u32) -> RunId {
    let run = fx.run(None);
    for n in 1..=calls {
        fx.report(run, 1, &Call::new(n, CallKind::Step, format!("s{n}"), json!({}))).unwrap();
        fx.complete(run, n, &Outcome::Ok, Some(&json!(n))).unwrap();
    }
    run
}

#[test]
fn a_fork_copies_the_parents_calls_before_its_point() {
    let mut fx = fx();
    let parent = finished(&mut fx, 5);
    let child = fx.run(Some((parent, 3)));
    let copied = fx.db.transaction(|tx| Ok(copy_fork(tx, parent, 3, child).unwrap())).unwrap();
    assert_eq!(copied, 2);
    let (p, c) = (fx.journal(parent), fx.journal(child));
    assert_eq!(
        c.iter().map(|e| (e.n, e.copied_from, e.pass)).collect::<Vec<_>>(),
        [(1, Some(parent), 0), (2, Some(parent), 0)]
    );
    assert_eq!((&c[1].done, &c[1].args_hash), (&p[1].done, &p[1].args_hash));
    // Call 3 runs fresh in the child.
    assert_eq!(
        fx.report(child, 1, &Call::new(3, CallKind::Step, "s3", json!({}))).unwrap(),
        Decision::Run
    );
    let (pr, at): (i64, i64) = fx
        .db
        .db()
        .query_row("SELECT parent_run, fork_at FROM runs WHERE id = ?1", [i(child.0)], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((pr, at), (i(parent.0), 3));
}

#[test]
fn a_fork_out_of_range_or_of_an_unknown_run_is_refused() {
    let mut fx = fx();
    let parent = finished(&mut fx, 2);
    let child = fx.run(Some((parent, 9)));
    let mut errs = Vec::new();
    fx.db
        .transaction(|tx| {
            errs.push(copy_fork(tx, parent, 9, child).unwrap_err());
            errs.push(copy_fork(tx, RunId(77), 1, child).unwrap_err());
            errs.push(copy_fork(tx, parent, 1, RunId(78)).unwrap_err());
            Ok(())
        })
        .unwrap();
    let codes: Vec<_> = errs.iter().map(RunError::code).collect();
    assert_eq!(codes, ["invalid", "not_found", "not_found"]);
    assert_eq!(fx.journal(child), []);
}
