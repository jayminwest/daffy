use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::fleet::{BASE, DB, FleetDb, FleetError};
use crate::procedure::runs::{self, NewRun};
use crate::{Clock, FakeClock};

/// The `procedures` table the runs refer to; its feature owns the real one.
const PROCEDURES: Schema = Schema {
    feature: "test_procedures",
    migrations: &["CREATE TABLE procedures (name TEXT PRIMARY KEY);
                   INSERT INTO procedures (name) VALUES ('nightly');"],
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
    db.migrate(&[BASE, PROCEDURES, runs::SCHEMA, SCHEMA]).unwrap();
    Fx { _dir: dir, db, clock }
}

impl Fx {
    fn run(&mut self) -> RunId {
        let new = NewRun {
            procedure: "nightly".into(),
            version: 1,
            trigger: "manual".into(),
            actor: "operator".into(),
            input: json!({}),
            seed: [0; 32],
            depth: 0,
            fork_of: None,
        };
        self.db.transaction(|tx| Ok(runs::insert(tx, &new).unwrap())).unwrap()
    }

    fn start(&mut self, run: RunId, max: u32) -> std::result::Result<Pass, Full> {
        self.db.transaction(|tx| start(tx, run, 1, "f", max)).unwrap()
    }

    fn end(&mut self, run: RunId, pass: u32, how: End) -> Option<String> {
        self.db.transaction(|tx| end(tx, run, pass, how)).unwrap()
    }

    fn kinds(&self) -> Vec<String> {
        self.db.events(crate::Seq(0), 100).unwrap().into_iter().map(|e| e.kind).collect()
    }
}

#[test]
fn the_schema_only_adds() {
    assert_eq!(SCHEMA.non_additive(), None);
}

#[test]
fn passes_count_up_per_run_and_name_their_vm() {
    let mut f = fx();
    let (a, b) = (f.run(), f.run());
    let p1 = f.start(a, 3).unwrap();
    assert_eq!((p1.pass, p1.vm.as_str(), p1.first_seen), (1, "f-r1-pass1", None));
    assert_eq!(f.end(a, 1, End::Lost).as_deref(), Some("f-r1-pass1"));
    assert_eq!(f.start(a, 3).unwrap().vm, "f-r1-pass2");
    assert_eq!(f.start(b, 3).unwrap().vm, "f-r2-pass1");
    let live: Vec<_> = live_keys(f.db.db()).unwrap().into_iter().collect();
    assert_eq!(live, vec![(a, 2), (b, 1)]);
    assert_eq!(
        f.kinds(),
        ["run_pass_started", "run_pass_ended", "run_pass_started", "run_pass_started"]
    );
    let ended = f.db.events(crate::Seq(0), 100).unwrap().remove(1);
    let payload = ended.payload::<RunPassEnded>().unwrap().unwrap();
    assert_eq!(payload, RunPassEnded { run: a, pass: 1, end: End::Lost });
}

#[test]
fn the_cap_counts_live_passes_fleet_wide() {
    let mut f = fx();
    let (a, b) = (f.run(), f.run());
    f.start(a, 1).unwrap();
    assert_eq!(f.start(b, 1), Err(Full::Cap { max: 1 }));
    assert_eq!(f.kinds(), ["run_pass_started"]);
    f.end(a, 1, End::Done).unwrap();
    assert_eq!(f.start(b, 1).unwrap().vm, "f-r2-pass1");
}

#[test]
fn a_pass_ends_once() {
    let mut f = fx();
    let a = f.run();
    f.start(a, 3).unwrap();
    assert!(f.end(a, 1, End::Done).is_some());
    assert_eq!(f.end(a, 1, End::Lost), None);
    assert_eq!(f.end(a, 7, End::Lost), None);
    let how: String =
        f.db.db()
            .query_row("SELECT end FROM run_passes WHERE run = 1 AND pass = 1", [], |r| r.get(0))
            .unwrap();
    assert_eq!(how, "done");
}

#[test]
fn a_pass_needs_its_run() {
    let mut f = fx();
    let e = f.db.transaction(|tx| start(tx, RunId(9), 1, "f", 3)).unwrap_err();
    assert!(matches!(e, FleetError::Storage { .. }), "{e}");
}

#[test]
fn removal_marks_the_row_or_says_orphan() {
    let mut f = fx();
    let a = f.run();
    f.start(a, 3).unwrap();
    f.end(a, 1, End::Done).unwrap();
    assert!(!f.db.transaction(|tx| removed(tx, "f-r1-pass1", a, 1)).unwrap());
    assert!(f.db.transaction(|tx| removed(tx, "f-r8-pass1", RunId(8), 1)).unwrap());
    let at: Option<i64> =
        f.db.db()
            .query_row("SELECT vm_removed FROM run_passes WHERE run = 1", [], |r| r.get(0))
            .unwrap();
    assert_eq!(at, Some(1_000));
    let rows = f.db.events(crate::Seq(0), 100).unwrap();
    let orphans: Vec<bool> = rows
        .iter()
        .filter_map(|e| e.payload::<ProcVmRemoved>().unwrap())
        .map(|p| p.orphan)
        .collect();
    assert_eq!(orphans, [false, true]);
}

#[test]
fn a_pass_whose_runner_never_asks_is_overdue_at_the_boot_timeout() {
    let mut f = fx();
    let (a, b) = (f.run(), f.run());
    f.start(a, 3).unwrap();
    f.start(b, 3).unwrap();
    let boot = Duration::from_mins(5);
    f.clock.advance(Duration::from_millis(299_999));
    assert_eq!(overdue(f.db.db(), f.clock.now(), boot).unwrap(), []);
    assert!(f.db.transaction(|tx| seen(tx, b, 1, "rt")).unwrap());
    assert!(!f.db.transaction(|tx| seen(tx, b, 1, "rt")).unwrap());
    f.clock.advance(Duration::from_millis(1));
    let late: Vec<_> =
        overdue(f.db.db(), f.clock.now(), boot).unwrap().into_iter().map(|p| p.run).collect();
    assert_eq!(late, [a]);
    let seen_at = live(f.db.db()).unwrap()[1].first_seen;
    assert_eq!(seen_at, Some(Timestamp(1_000 + 300_000 - 1)));
}
