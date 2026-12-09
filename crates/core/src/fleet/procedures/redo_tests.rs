//! `resume` and `fork` on a real fleet.db (`fleetd/procedures.md`, "Run
//! errors", "Fork", "Tests").

use std::time::Duration;

use serde_json::json;

use super::super::runner_tests::{T, dispatched, fleet, kinds, pass_of, report, start, status};
use super::*;
use crate::fleet::procedures::runner::{self, Reported};
use crate::fleet::procedures::{Rules, queue, save, startable, starting};
use crate::fleet::supervision;
use crate::procedure::journal::{CallKind, Outcome};
use crate::procedure::passes::End;
use crate::procedure::wire::{CallDone, RunEnd};

fn decision(t: &mut T, run: RunId, pass: u32, n: u32, name: &str, arg: i64) -> String {
    let asked = report(CallKind::Step, name, json!(arg));
    match runner::report(&mut t.db, run, pass, n, &asked).unwrap() {
        Reported::Decided(d) => d.decision,
        Reported::Failed { code, .. } => code.to_owned(),
    }
}

fn done(t: &mut T, run: RunId, pass: u32, n: u32) {
    let ok = CallDone { outcome: Outcome::Ok, result: Some(json!(n)) };
    runner::call_done(&mut t.db, run, pass, n, &ok, 1_000).unwrap();
}

/// A run whose pass made step calls `a`, `b`, `c` (args 1, 2, 3), each
/// done, and returned.
fn finished(t: &mut T) -> RunId {
    let (run, pass) = dispatched(t);
    runner::take(&mut t.db, run, pass, 1).unwrap();
    for (n, name) in [(1, "a"), (2, "b"), (3, "c")] {
        assert_eq!(decision(t, run, pass, n, name, i64::from(n)), "run");
        done(t, run, pass, n);
    }
    let end = RunEnd::Ok { ok: true, result: json!(6) };
    runner::end(&mut t.db, run, pass, &end, 1_000).unwrap();
    run
}

#[test]
fn resume_queues_a_lost_run_on_its_journal_and_counts_passes_from_there() {
    let mut t = fleet("limits: { max_passes: 1 }, on_lost: \"fail\"");
    let (run, pass) = dispatched(&mut t);
    runner::take(&mut t.db, run, pass, 1).unwrap();
    assert_eq!(decision(&mut t, run, pass, 1, "a", 1), "run");
    done(&mut t, run, pass, 1);
    assert_eq!(decision(&mut t, run, pass, 2, "b", 2), "run");
    runner::lose(&mut t.db, run, pass, End::Lost, "no heartbeat").unwrap();
    assert_eq!(status(&t.db, run), ("failed".into(), Some("lost".into()), 1));
    t.clock.advance(Duration::from_secs(1));
    assert_eq!(resume(&mut t.db, run, &Actor::Operator).unwrap(), run);
    assert_eq!(status(&t.db, run), ("queued".into(), None, 1));
    let r = super::super::run(t.db.db(), run.0).unwrap();
    assert_eq!((r.error, r.started_at, r.ended_at), (None, None, None));
    assert!(kinds(&t.db).contains(&"run_resumed".to_owned()));
    // The next pass replays: call 1 from the journal, call 2 again.
    let pass = pass_of(&mut t, run);
    runner::take(&mut t.db, run, pass, 1).unwrap();
    assert_eq!(decision(&mut t, run, pass, 1, "a", 1), "answer");
    assert_eq!(decision(&mut t, run, pass, 2, "b", 2), "run_again");
    // max_passes counts from the resume: this pass is its first, and last.
    runner::lose(&mut t.db, run, pass, End::Lost, "gone").unwrap();
    assert_eq!(status(&t.db, run).1.as_deref(), Some("lost"));
}

#[test]
fn resume_refuses_a_run_not_ended_succeeded_or_failed_for_a_fork() {
    let mut t = fleet("");
    let (run, pass) = dispatched(&mut t);
    let e = resume(&mut t.db, run, &Actor::Operator).unwrap_err();
    assert_eq!(e.code(), "conflict");
    assert!(e.hint().unwrap().contains("daffy proc cancel 1"), "{:?}", e.hint());
    runner::take(&mut t.db, run, pass, 1).unwrap();
    let end = RunEnd::Error {
        error: crate::procedure::wire::RunError {
            code: "script_error".into(),
            message: "x".into(),
        },
    };
    runner::end(&mut t.db, run, pass, &end, 1_000).unwrap();
    let e = resume(&mut t.db, run, &Actor::Operator).unwrap_err();
    assert_eq!(e.to_string(), "run 1 is not resumable: failed (script_error)");
    assert!(e.hint().unwrap().contains("daffy proc fork 1 --at"), "{:?}", e.hint());
    let ok = finished(&mut t);
    assert_eq!(resume(&mut t.db, ok, &Actor::Operator).unwrap_err().code(), "conflict");
    assert_eq!(resume(&mut t.db, RunId(99), &Actor::Operator).unwrap_err().code(), "not_found");
}

#[test]
fn resume_and_fork_are_refused_while_the_kill_switch_is_on_or_the_procedure_is_off() {
    let mut t = fleet("");
    let cancelled = queue(&mut t.db, &start(0), 4).unwrap();
    runner::cancel(&mut t.db, cancelled, &Actor::Operator, "").unwrap();
    supervision::kill(&mut t.db, &Actor::Operator, "stop").unwrap();
    assert_eq!(resume(&mut t.db, cancelled, &Actor::Operator).unwrap_err().code(), "kill_switch");
    assert_eq!(
        fork(&mut t.db, cancelled, 1, None, &Actor::Operator).unwrap_err().code(),
        "kill_switch"
    );
    supervision::unkill(&mut t.db, &Actor::Operator, "go").unwrap();
    crate::fleet::procedures::set_enabled(&mut t.db, "nightly", false, &Actor::Operator).unwrap();
    assert_eq!(resume(&mut t.db, cancelled, &Actor::Operator).unwrap_err().code(), "disabled");
    crate::fleet::procedures::set_enabled(&mut t.db, "nightly", true, &Actor::Operator).unwrap();
    assert_eq!(resume(&mut t.db, cancelled, &Actor::Operator).unwrap(), cancelled);
    assert_eq!(status(&t.db, cancelled).0, "queued");
}

#[test]
fn a_fork_copies_the_calls_before_at_and_runs_the_rest_fresh() {
    let mut t = fleet("");
    let parent = finished(&mut t);
    let child = fork(&mut t.db, parent, 3, None, &Actor::Operator).unwrap();
    let r = super::super::run(t.db.db(), child.0).unwrap();
    assert_eq!((r.trigger.as_str(), r.parent_run, r.fork_at), ("fork", Some(parent.0), Some(3)));
    let journal = runs::journal(t.db.db(), child, 1).unwrap();
    assert_eq!(
        journal.iter().map(|e| (e.n, e.pass, e.copied_from)).collect::<Vec<_>>(),
        [(1, 0, Some(parent)), (2, 0, Some(parent))]
    );
    let pass = pass_of(&mut t, child);
    let info = runner::take(&mut t.db, child, pass, 1).unwrap();
    assert_eq!(info.seed, "07".repeat(32), "the parent's seed");
    assert_eq!(decision(&mut t, child, pass, 1, "a", 1), "answer");
    assert_eq!(decision(&mut t, child, pass, 2, "b", 2), "answer");
    assert_eq!(decision(&mut t, child, pass, 3, "c", 3), "run");
    // The parent never changes.
    assert_eq!(runs::journal(t.db.db(), parent, 1).unwrap().len(), 3);
    assert_eq!(status(&t.db, parent).0, "succeeded");
}

#[test]
fn a_fork_needs_an_ended_parent_a_call_in_range_and_a_version_that_matches() {
    let mut t = fleet("");
    let live = queue(&mut t.db, &start(0), 4).unwrap();
    let e = fork(&mut t.db, live, 1, None, &Actor::Operator).unwrap_err();
    assert_eq!((e.code(), e.to_string()), ("conflict", "run 1 has not ended: queued".into()));
    runner::cancel(&mut t.db, live, &Actor::Operator, "").unwrap();
    let parent = finished(&mut t);
    assert_eq!(fork(&mut t.db, parent, 5, None, &Actor::Operator).unwrap_err().code(), "invalid");
    assert_eq!(fork(&mut t.db, parent, 0, None, &Actor::Operator).unwrap_err().code(), "invalid");
    assert_eq!(
        fork(&mut t.db, parent, 4, Some(9), &Actor::Operator).unwrap_err().code(),
        "not_found"
    );
    assert_eq!(
        fork(&mut t.db, RunId(99), 1, None, &Actor::Operator).unwrap_err().code(),
        "not_found"
    );
    // Version 2 makes call 2 with other args: its fork fails diverged there.
    let v2 = "export const meta = { name: \"nightly\" };\n\
              export default async function (input) { return 2; }\n";
    save(&mut t.db, "nightly", v2, &Actor::Operator, "", &Rules::default()).unwrap();
    let child = fork(&mut t.db, parent, 3, Some(2), &Actor::Operator).unwrap();
    assert_eq!(super::super::run(t.db.db(), child.0).unwrap().version, 2);
    let pass = pass_of(&mut t, child);
    runner::take(&mut t.db, child, pass, 1).unwrap();
    assert_eq!(decision(&mut t, child, pass, 1, "a", 1), "answer");
    assert_eq!(decision(&mut t, child, pass, 2, "b", 5), "diverged");
    assert_eq!(status(&t.db, child).1.as_deref(), Some("journal_diverged"));
}

/// The dispatch makes a pass's VM, then marks the run `starting`; a
/// cancel and a resume in between end that pass and queue the run again.
/// The late `starting` names the ended pass, so the run stays queued and
/// the dispatch starts its next pass (daffy-3992a7).
#[test]
fn a_late_starting_for_a_pass_a_cancel_ended_leaves_the_resumed_run_queued() {
    let mut t = fleet("");
    let run = queue(&mut t.db, &start(0), 4).unwrap();
    let pass = pass_of(&mut t, run);
    runner::cancel(&mut t.db, run, &Actor::Operator, "").unwrap();
    assert_eq!(resume(&mut t.db, run, &Actor::Operator).unwrap(), run);
    assert!(!starting(&mut t.db, run, pass).unwrap());
    assert_eq!(status(&t.db, run).0, "queued");
    assert_eq!(startable(t.db.db()).unwrap(), [(run, 1)]);
    let next = pass_of(&mut t, run);
    assert!(starting(&mut t.db, run, next).unwrap());
    assert_eq!(status(&t.db, run).0, "starting");
}
