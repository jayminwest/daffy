use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::fleet::{BASE, DB, FleetDb, Schema};
use crate::procedure::journal::{Call, Outcome};
use crate::procedure::passes::{self, End};
use crate::procedure::runs::{self, NewRun};
use crate::{Clock, FakeClock, Timestamp};

/// The `procedures` table the runs refer to; its feature owns the real one.
const PROCEDURES: Schema = Schema {
    feature: "test_procedures",
    migrations: &["CREATE TABLE procedures (name TEXT PRIMARY KEY);
                   INSERT INTO procedures (name) VALUES ('nightly');"],
};

struct Fx {
    _dir: tempfile::TempDir,
    db: FleetDb,
}

/// Run 1 of `nightly` with live pass 1.
fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(Timestamp::from_millis(1_000)));
    let mut db = FleetDb::open(&dir.path().join(DB), clock).unwrap();
    db.migrate(&[BASE, PROCEDURES, runs::SCHEMA, passes::SCHEMA]).unwrap();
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
    let mut fx = Fx { _dir: dir, db };
    fx.db.transaction(|tx| Ok(runs::insert(tx, &new).unwrap())).unwrap();
    fx.pass();
    fx
}

const RUN: RunId = RunId(1);

impl Fx {
    fn pass(&mut self) {
        self.db.transaction(|tx| passes::start(tx, RUN, 1, "f", 9)).unwrap().unwrap();
    }

    fn report(&mut self, call: &Call) {
        self.db.transaction(|tx| Ok(runs::report(tx, RUN, 1, 1, call, 100).unwrap())).unwrap();
    }

    fn check(&self, pass: u32, raw: Option<&str>, script: bool) -> Result<RunCaller, RunRefused> {
        check(self.db.db(), RUN, pass, raw, script).unwrap()
    }

    fn code(&self, pass: u32, raw: &str, script: bool) -> String {
        match self.check(pass, Some(raw), script) {
            Ok(c) => panic!("{raw} passed: {c:?}"),
            Err(RunRefused::Stale(_)) => RunRefused::STALE.into(),
            Err(RunRefused::Refused(r)) => r.code.as_str().into(),
        }
    }

    fn status(&self, status: &str) {
        self.db.db().execute("UPDATE runs SET status = ?1", [status]).unwrap();
    }
}

fn agent_call(n: u32) -> Call {
    Call::new(n, CallKind::Agent, "review", json!({"definition": "pm", "prompt": "p"}))
}

#[test]
fn run_paths_parse_exactly_and_print_back() {
    for raw in ["run-1", "run-42", "run-1/c1-1", "run-7/c12-3", "run-0", "run-7/e2-c12-3"] {
        assert_eq!(RunPath::parse(raw).unwrap().to_string(), raw);
    }
    let call = |epoch, n, k| Some(RunPath::Call { run: RunId(7), epoch, n, k });
    assert_eq!(RunPath::parse("run-7/c12-3"), call(1, 12, 3));
    assert_eq!(RunPath::parse("run-7/e10-c12-3"), call(10, 12, 3));
    assert_eq!(RunPath::parse("run-7").map(|p| p.run()), Some(RunId(7)));
    for bad in [
        "",
        "run",
        "run-",
        "run-01",
        "run-+1",
        "run-1/",
        "run-1/c1",
        "run-1/c1-",
        "run-1/c-1",
        "run-1/c01-1",
        "run-1/c1-1/x",
        "run-1/x1-1",
        "pm",
        "pm/c1-1",
        "run-1 ",
        "run-1/c1-+1",
        // Epoch 1 has no epoch part: one path per call.
        "run-1/e1-c1-1",
        "run-1/e0-c1-1",
        "run-1/e02-c1-1",
        "run-1/e2c1-1",
        "run-1/e2-",
        "run-1/e-c1-1",
        "run-1/c1-1-e2",
    ] {
        assert_eq!(RunPath::parse(bad), None, "{bad:?}");
    }
}

#[test]
fn a_started_agent_call_of_the_live_pass_passes_with_its_procedure_and_epoch() {
    let mut fx = fx();
    fx.report(&agent_call(1));
    let c = fx.check(1, Some("run-1/c1-1"), false).unwrap();
    assert_eq!(
        c,
        RunCaller {
            path: RunPath::Call { run: RUN, epoch: 1, n: 1, k: 1 },
            procedure: "nightly".into(),
            epoch: 1,
        }
    );
    // The script's own path is the gateway's only, and the default.
    assert_eq!(fx.check(1, None, true).unwrap().path, RunPath::Script(RUN));
    assert_eq!(fx.code(1, "run-1", false), "wrong_agent");
}

#[test]
fn another_run_a_wrong_try_an_unknown_or_done_call_and_a_step_are_wrong_agent() {
    let mut fx = fx();
    fx.report(&agent_call(1));
    fx.report(&Call::new(2, CallKind::Step, "s", json!({})));
    for raw in ["run-2", "run-2/c1-1", "run-1/c1-2", "run-1/c3-1", "run-1/c2-1", "pm", "x"] {
        assert_eq!(fx.code(1, raw, true), "wrong_agent", "{raw}");
    }
    fx.db.transaction(|tx| Ok(runs::complete(tx, RUN, 1, 1, &Outcome::Ok, None).unwrap())).unwrap();
    assert_eq!(fx.code(1, "run-1/c1-1", false), "wrong_agent");
}

#[test]
fn an_old_or_ended_pass_is_stale_and_an_ended_run_is_run_ended() {
    let mut fx = fx();
    fx.report(&agent_call(1));
    assert_eq!(fx.code(2, "run-1/c1-1", false), "stale_pass");
    fx.db.transaction(|tx| passes::end(tx, RUN, 1, End::Lost)).unwrap();
    assert_eq!(fx.code(1, "run-1/c1-1", false), "stale_pass");
    fx.pass();
    assert_eq!(fx.code(1, "run-1/c1-1", false), "stale_pass");
    assert!(fx.check(2, Some("run-1/c1-1"), false).is_ok());
    for status in ENDED {
        fx.status(status);
        assert_eq!(fx.code(2, "run-1/c1-1", false), "run_ended", "{status}");
    }
    let none = check(fx.db.db(), RunId(9), 1, None, true).unwrap();
    assert!(matches!(none, Err(RunRefused::Stale(t)) if t.contains("no run 9")));
}

#[test]
fn an_execute_is_logged_when_its_started_entry_has_its_tool_and_args() {
    let mut fx = fx();
    let args: Value = json!({"title": "t"});
    fx.report(&Call::new(1, CallKind::Execute, "github.create_issue", args.clone()));
    let logged = |fx: &Fx, tool: &str, args: &Value, n| {
        execute_logged(fx.db.db(), RUN, 1, n, tool, args).unwrap()
    };
    assert_eq!(logged(&fx, "github.create_issue", &args, 1), None);
    let other = logged(&fx, "github.create_issue", &json!({"title": "u"}), 1).unwrap();
    assert!(other.contains("is logged as execute github.create_issue"), "{other}");
    assert!(logged(&fx, "github.close_issue", &args, 1).is_some());
    assert!(logged(&fx, "github.create_issue", &args, 2).unwrap().contains("has no call 2"));
    fx.db.transaction(|tx| Ok(runs::complete(tx, RUN, 1, 1, &Outcome::Ok, None).unwrap())).unwrap();
    assert!(logged(&fx, "github.create_issue", &args, 1).unwrap().contains("is done"));
}

#[test]
fn a_replica_request_takes_a_started_or_done_agent_calls_log_of_the_live_pass_even_after_the_end() {
    let mut fx = fx();
    fx.report(&agent_call(1));
    fx.report(&Call::new(2, CallKind::Step, "s", json!({})));
    let log =
        |fx: &Fx, pass, raw: Option<&str>| match check_log(fx.db.db(), RUN, pass, raw).unwrap() {
            Ok(c) => c.path.to_string(),
            Err(RunRefused::Stale(_)) => RunRefused::STALE.into(),
            Err(RunRefused::Refused(r)) => r.code.as_str().into(),
        };
    assert_eq!(log(&fx, 1, Some("run-1/c1-1")), "run-1/c1-1");
    // The script has no log; another run's, another try's or a step's path is no log of it.
    for raw in [
        None,
        Some("run-1"),
        Some("run-2/c1-1"),
        Some("run-1/c1-2"),
        Some("run-1/c2-1"),
        Some("pm"),
    ] {
        assert_eq!(log(&fx, 1, raw), "wrong_agent", "{raw:?}");
    }
    // Its tail after its result, and after the run's end, while the pass is live.
    fx.db.transaction(|tx| Ok(runs::complete(tx, RUN, 1, 1, &Outcome::Ok, None).unwrap())).unwrap();
    fx.status("succeeded");
    assert_eq!(log(&fx, 1, Some("run-1/c1-1")), "run-1/c1-1");
    assert_eq!(log(&fx, 2, Some("run-1/c1-1")), "stale_pass");
    fx.db.transaction(|tx| passes::end(tx, RUN, 1, End::Lost)).unwrap();
    assert_eq!(log(&fx, 1, Some("run-1/c1-1")), "stale_pass");
}

#[test]
fn after_a_restart_only_the_new_epochs_paths_pass_and_the_old_ones_are_wrong_agent() {
    let mut fx = fx();
    fx.report(&agent_call(1));
    // `on_lost = restart`: epoch 2 and a new pass, whose call 1 runs again.
    fx.db.transaction(|tx| passes::end(tx, RUN, 1, End::Lost)).unwrap();
    fx.db.db().execute("UPDATE runs SET epoch = 2", []).unwrap();
    fx.db.transaction(|tx| passes::start(tx, RUN, 2, "f", 9)).unwrap().unwrap();
    fx.db.transaction(|tx| Ok(runs::report(tx, RUN, 2, 2, &agent_call(1), 100).unwrap())).unwrap();
    let c = fx.check(2, Some("run-1/e2-c1-1"), false).unwrap();
    assert_eq!((c.path, c.epoch), (RunPath::Call { run: RUN, epoch: 2, n: 1, k: 1 }, 2));
    let log = check_log(fx.db.db(), RUN, 2, Some("run-1/e2-c1-1")).unwrap().unwrap();
    assert_eq!(log.path.to_string(), "run-1/e2-c1-1");
    for raw in ["run-1/c1-1", "run-1/e3-c1-1"] {
        assert_eq!(fx.code(2, raw, false), "wrong_agent", "{raw}");
        let refused = check_log(fx.db.db(), RUN, 2, Some(raw)).unwrap();
        assert!(matches!(refused, Err(RunRefused::Refused(_))), "{raw}: {refused:?}");
    }
}
