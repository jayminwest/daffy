//! `run_logs`: a run's console lines from its current pass, on a real
//! fleet.db (`fleetd/procedures.md`, "Tables"; `core/procedure.md`, "Logs").

use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::fleet::procedures::{self as procs, Rules, Start, runner};
use crate::fleet::{Actor, BASE, DB, definitions};
use crate::procedure::runs;
use crate::procedure::wire::{MAX_LINE, RunEnd};
use crate::{Clock, FakeClock};

fn fleet() -> (FleetDb, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut db = FleetDb::open(&dir.path().join(DB), clock).unwrap();
    let all = [BASE, definitions::SCHEMA, procs::SCHEMA, runs::SCHEMA, passes::SCHEMA, SCHEMA];
    db.migrate(&all).unwrap();
    let text = "export const meta = { name: \"nightly\" };\n\
                export default async function (input) { return 1; }\n";
    procs::add(&mut db, "nightly", text, &Actor::Operator, "", &Rules::default()).unwrap();
    (db, dir)
}

/// A queued run and its first pass.
fn dispatched(db: &mut FleetDb) -> (RunId, u32) {
    let start = Start {
        procedure: "nightly",
        trigger: "manual",
        actor: &Actor::Operator,
        input: json!({ "args": {} }),
        depth: 0,
        seed: [7; 32],
    };
    let run = procs::queue(db, &start, 4).unwrap();
    let pass = db.transaction(|tx| Ok(passes::start(tx, run, 1, "f", 8)?.unwrap().pass)).unwrap();
    (run, pass)
}

fn line(text: &str, stream: &str) -> LogLine {
    LogLine { pass: 9, after: 2, stream: stream.into(), line: text.into() }
}

#[test]
fn lines_of_the_current_pass_are_kept_in_order_with_the_callers_pass() {
    let (mut db, _dir) = fleet();
    let (run, pass) = dispatched(&mut db);
    append(&mut db, run, pass, &[line("one", "out"), line("two", "err")]).unwrap();
    append(&mut db, run, pass, &[line("three", "weird"), line(&"é".repeat(3000), "out")]).unwrap();
    let all = lines(db.db(), run.0, 0, 100).unwrap();
    let text: Vec<(u64, u32, u32, &str)> =
        all.iter().map(|l| (l.seq, l.pass, l.after, l.stream.as_str())).collect();
    assert_eq!(
        text,
        [(1, pass, 2, "out"), (2, pass, 2, "err"), (3, pass, 2, "out"), (4, pass, 2, "out")]
    );
    assert_eq!(all[0].line, "one");
    assert_eq!(all[3].line.len(), MAX_LINE);
    let after = lines(db.db(), run.0, 2, 1).unwrap();
    assert_eq!(after.iter().map(|l| l.seq).collect::<Vec<_>>(), [3]);
    let e = lines(db.db(), 99, 0, 1).unwrap_err();
    assert_eq!(e.code(), "not_found");
}

#[test]
fn a_stale_pass_or_an_ended_run_stores_nothing() {
    let (mut db, _dir) = fleet();
    let (run, pass) = dispatched(&mut db);
    let e = append(&mut db, run, pass + 1, &[line("zombie", "out")]).unwrap_err();
    assert_eq!(e.code(), "stale_pass");
    runner::end(&mut db, run, pass, &RunEnd::Ok { ok: true, result: json!(1) }, 1024).unwrap();
    let e = append(&mut db, run, pass, &[line("late", "out")]).unwrap_err();
    assert_eq!(e.code(), "run_ended");
    assert_eq!(lines(db.db(), run.0, 0, 100).unwrap().len(), 0);
}

#[test]
fn a_run_keeps_at_most_max_lines_and_says_where_it_cut() {
    let (mut db, _dir) = fleet();
    let (run, pass) = dispatched(&mut db);
    let many: Vec<LogLine> = (0..MAX_LINES + 5).map(|n| line(&n.to_string(), "out")).collect();
    append(&mut db, run, pass, &many).unwrap();
    append(&mut db, run, pass, &[line("more", "out")]).unwrap();
    let limit = usize::try_from(MAX_LINES).unwrap() + 10;
    let all = lines(db.db(), run.0, 0, limit).unwrap();
    assert_eq!(all.len(), limit - 10);
    let last = all.last().unwrap();
    assert_eq!((last.seq, last.stream.as_str(), last.line.as_str()), (MAX_LINES, "err", CUT));
}

#[test]
fn the_tail_is_the_newest_lines_oldest_first() {
    let (mut db, _dir) = fleet();
    let (run, pass) = dispatched(&mut db);
    let three = [line("one", "out"), line("two", "out"), line("three", "err")];
    append(&mut db, run, pass, &three).unwrap();
    let tail: Vec<String> = tail(db.db(), run.0, 2).unwrap().into_iter().map(|l| l.line).collect();
    assert_eq!(tail, ["two", "three"]);
    assert_eq!(super::tail(db.db(), 99, 2).unwrap_err().code(), "not_found");
}
