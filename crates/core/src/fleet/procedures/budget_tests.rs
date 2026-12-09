//! A run's budgets and its procedure's caps (`fleetd/procedures.md`,
//! "Budgets"; invariant 7), on a real fleet.db with `model_calls` rows.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::budget::{self, ends_run};
use super::runner::{self, Freed, Reported};
use super::*;
use crate::fleet::{Actor, AgentName, BASE, DB, FleetDb, definitions};
use crate::procedure::journal::{CallKind, Outcome, RunId, call_hash};
use crate::procedure::passes;
use crate::procedure::runs;
use crate::procedure::wire::Report;
use crate::proxy::{self, Code, Stop};
use crate::{Clock, FakeClock};

const PM_DEF: &str =
    "name = \"pm\"\nidentity = \"you plan\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";

struct T {
    db: FleetDb,
    clock: Arc<FakeClock>,
    _dir: tempfile::TempDir,
}

fn text(cost: &str) -> String {
    format!(
        "export const meta = {{ name: \"nightly\", limits: {{ cost: {cost}, concurrency: 4 }} }};\n\
         export default async function (input) {{ return 1; }}\n"
    )
}

fn fleet(cost: &str) -> T {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let mut db = FleetDb::open(&dir.path().join(DB), dyn_clock).unwrap();
    let schemas = [BASE, definitions::SCHEMA, SCHEMA, runs::SCHEMA, passes::SCHEMA];
    db.migrate(&schemas).unwrap();
    db.migrate(&[caps::SCHEMA, proxy::SCHEMA]).unwrap();
    definitions::add(&mut db, AgentName::parse("pm").unwrap(), PM_DEF, "operator", "").unwrap();
    add(&mut db, "nightly", &text(cost), &Actor::Operator, "", &Rules::default()).unwrap();
    T { db, clock, _dir: dir }
}

fn start() -> Start<'static> {
    Start {
        procedure: "nightly",
        trigger: "manual",
        actor: &Actor::Operator,
        input: json!({ "args": {} }),
        depth: 0,
        seed: [7; 32],
    }
}

/// A run with a live pass, its runner past `GET /v1/proc/run`.
fn running(t: &mut T) -> (RunId, u32) {
    let run = queue(&mut t.db, &start(), 4).unwrap();
    let pass = t.db.transaction(|tx| Ok(passes::start(tx, run, 1, "f", 8)?.unwrap().pass)).unwrap();
    assert!(starting(&mut t.db, run, pass).unwrap());
    runner::take(&mut t.db, run, pass, 5_000).unwrap();
    (run, pass)
}

/// A finished model call of `agent` that cost `usd`, started now.
fn spend(t: &mut T, agent: &str, usd: f64) {
    t.db.db()
        .execute(
            "INSERT INTO model_calls (agent, step_id, started_at, duration_ms, model,
               request_hash, bytes, status, cost_micros)
             VALUES (?1, 1, ?2, 10, 'm', 'h', 1, 200, ?3)",
            rusqlite::params![agent, t.clock.now().as_millis(), proxy::micros(usd)],
        )
        .unwrap();
}

fn check(t: &T, run: RunId, model: &str) -> Result<(), Stop> {
    budget::check(t.db.db(), run, model, t.clock.now())
}

fn refused(r: Result<(), Stop>) -> proxy::Refusal {
    match r {
        Err(Stop::Refused(r)) => r,
        other => panic!("not refused: {other:?}"),
    }
}

fn caps_set(t: &mut T, daily: Option<&str>, models: Option<&[&str]>) {
    let change = CapChange {
        daily_cost: daily.map(|d| Some(crate::units::Usd::parse(d).unwrap())),
        models: models.map(|m| Some(m.iter().map(|s| (*s).to_owned()).collect())),
    };
    set_caps(&mut t.db, "nightly", &change, &Actor::Operator).unwrap();
}

#[test]
fn a_run_at_its_limits_cost_is_refused_until_a_push_raises_it() {
    let mut t = fleet("2");
    let (run, _) = running(&mut t);
    let (other, _) = running(&mut t);
    spend(&mut t, "run-1/c1-1", 1.5);
    spend(&mut t, "run-1", 0.51);
    // Another run's calls, and an agent whose name only starts alike, count not.
    spend(&mut t, &format!("run-{}/c1-1", other.0), 5.0);
    spend(&mut t, "run-10", 5.0);
    let r = refused(check(&t, run, "m"));
    assert_eq!(r.code, Code::RunBudget);
    assert_eq!(
        r.message,
        "run_budget: run 1 of nightly spent $2.01. Its limits.cost is $2.00. Raise limits.cost (daffy proc push), then daffy proc resume 1."
    );
    assert!(ends_run(r.code) && !r.code.is_budget());
    // The window does not apply: a run's cost is all of its calls.
    t.clock.advance(Duration::from_hours(48));
    assert_eq!(refused(check(&t, run, "m")).code, Code::RunBudget);
    save(&mut t.db, "nightly", &text("3"), &Actor::Operator, "", &Rules::default()).unwrap();
    check(&t, run, "m").unwrap();
}

#[test]
fn a_procedures_daily_cap_sums_its_runs_over_24_h() {
    let mut t = fleet("10");
    let (a, _) = running(&mut t);
    let (b, _) = running(&mut t);
    spend(&mut t, "run-1/c1-1", 0.6);
    check(&t, b, "m").unwrap();
    caps_set(&mut t, Some("1"), None);
    t.clock.advance(Duration::from_hours(1));
    spend(&mut t, "run-2/c2-1", 0.4);
    let r = refused(check(&t, b, "m"));
    assert_eq!(r.code, Code::ProcBudget);
    assert_eq!(
        r.message,
        "proc_budget: procedure nightly spent $1.00 in the last 24 h. Its daily_cost cap is $1.00. Raise it with daffy proc cap nightly --daily <usd> or turn it off with --daily off, then daffy proc resume 2."
    );
    assert_eq!(budget::procedure_spent(t.db.db(), "nightly", t.clock.now()).unwrap(), 1_000_000);
    // Run 1's call leaves the window.
    t.clock.advance(Duration::from_hours(23));
    check(&t, a, "m").unwrap();
}

#[test]
fn the_fleet_budget_holds_a_run_and_names_proc_resume() {
    let mut t = fleet("10");
    let (run, _) = running(&mut t);
    spend(&mut t, "pm", 3.0);
    let three = crate::units::Usd::parse("3").unwrap();
    proxy::calls::set_fleet_budget(&mut t.db, &Actor::Operator, Some(three)).unwrap();
    let r = refused(check(&t, run, "m"));
    assert_eq!(r.code, Code::FleetBudget);
    assert!(r.message.ends_with("then daffy proc resume 1."), "{r:?}");
}

#[test]
fn a_model_outside_the_caps_is_refused_at_the_proxy_and_done_at_the_report() {
    let mut t = fleet("10");
    let (run, pass) = running(&mut t);
    caps_set(&mut t, None, Some(&["a"]));
    let r = refused(check(&t, run, "m"));
    assert_eq!(r.code, Code::ModelNotAllowed);
    assert!(r.message.contains("model m is not in the caps of procedure nightly (a)"), "{r:?}");
    check(&t, run, "a").unwrap();
    let args = json!({ "prompt": "hi", "definition": "pm" });
    let asked = Report {
        kind: CallKind::Agent,
        name: "agent".into(),
        args_hash: call_hash(CallKind::Agent, "agent", &args),
        args,
    };
    let Reported::Decided(d) = runner::report(&mut t.db, run, pass, 1, &asked).unwrap() else {
        panic!("failed")
    };
    let done = d.done.unwrap();
    assert_eq!(d.decision, "answer");
    let Outcome::Error { code, .. } = done.outcome else { panic!("{:?}", done.outcome) };
    assert_eq!(code, "model_not_allowed");
    // Once the caps hold its model, the call runs.
    caps_set(&mut t, None, Some(&["m", "a"]));
    let args = json!({ "prompt": "hi", "definition": "pm" });
    let asked = Report { args_hash: call_hash(CallKind::Agent, "agent", &args), args, ..asked };
    let Reported::Decided(d) = runner::report(&mut t.db, run, pass, 2, &asked).unwrap() else {
        panic!("failed")
    };
    assert_eq!(d.decision, "run");
}

/// No row is no caps; a caps table that cannot be read is an error at
/// the proxy and at the report, never `model_not_allowed` (daffy-b5971a).
#[test]
fn a_failed_read_of_the_caps_is_an_error_not_a_refusal() {
    let mut t = fleet("10");
    let (run, pass) = running(&mut t);
    check(&t, run, "m").unwrap();
    t.db.db().execute_batch("DROP TABLE procedure_caps").unwrap();
    match check(&t, run, "m") {
        Err(Stop::Failed(why)) => {
            assert!(why.starts_with("cannot read the caps of procedure nightly: "), "{why}");
            assert!(why.contains("procedure_caps"), "{why}");
        }
        other => panic!("not failed: {other:?}"),
    }
    let args = json!({ "prompt": "hi", "definition": "pm" });
    let asked = Report {
        kind: CallKind::Agent,
        name: "agent".into(),
        args_hash: call_hash(CallKind::Agent, "agent", &args),
        args,
    };
    let e = runner::report(&mut t.db, run, pass, 1, &asked).unwrap_err();
    assert!(matches!(e, ProcedureError::Caps { .. }), "{e:?}");
    assert_eq!(e.code(), "error");
    assert!(e.hint().unwrap().contains("procedure_caps"), "{e:?}");
    // The report's transaction rolled back: the call is not in the journal.
    let none: [crate::procedure::journal::Entry; 0] = [];
    assert_eq!(runs::journal(t.db.db(), run, 1).unwrap(), none);
}

#[test]
fn a_budget_refusal_fails_the_run_and_frees_its_vm_and_the_cost_rolls_up() {
    let mut t = fleet("10");
    let (run, pass) = running(&mut t);
    spend(&mut t, "run-1/c1-1", 0.25);
    spend(&mut t, "run-1", 0.5);
    budget::roll_up(&mut t.db, run).unwrap();
    assert_eq!(super::run(t.db.db(), 1).unwrap().cost_micros, 750_000);
    let freed = budget::fail(&mut t.db, run, "run_budget: spent").unwrap();
    assert_eq!(freed, [Freed { run, pass, vm: "f-r1-pass1".into() }]);
    let r = super::run(t.db.db(), 1).unwrap();
    assert_eq!((r.status.as_str(), r.error_code.as_deref()), ("failed", Some("budget")));
    assert_eq!(r.error.as_deref(), Some("run_budget: spent"));
    // A second refusal of the ended run changes nothing.
    assert_eq!(budget::fail(&mut t.db, run, "again").unwrap(), []);
}

#[test]
fn caps_change_only_when_they_differ_and_each_change_is_an_event() {
    let mut t = fleet("10");
    assert_eq!(caps(t.db.db(), "nightly").unwrap(), Caps::default());
    assert_eq!(caps(t.db.db(), "weekly").unwrap_err().code(), "not_found");
    caps_set(&mut t, Some("5"), Some(&[" a ", "", "b"]));
    caps_set(&mut t, Some("5"), None);
    let got = caps(t.db.db(), "nightly").unwrap();
    assert_eq!(got.row("nightly").daily_cost.as_deref(), Some("5.00"));
    assert_eq!(got.models, Some(vec!["a".to_owned(), "b".to_owned()]));
    let off = CapChange { daily_cost: Some(None), models: Some(None) };
    assert_eq!(set_caps(&mut t.db, "nightly", &off, &Actor::Operator).unwrap(), Caps::default());
    let sets: Vec<ProcCapSet> =
        t.db.events(crate::Seq(0), 100)
            .unwrap()
            .iter()
            .filter_map(|e| e.payload::<ProcCapSet>().unwrap())
            .collect();
    assert_eq!(sets.len(), 2);
    assert_eq!((sets[1].daily_cost.as_deref(), sets[1].models.as_ref()), (None, None));
    remove(&mut t.db, "nightly", &Actor::Operator).unwrap();
    let e = set_caps(&mut t.db, "nightly", &off, &Actor::Operator).unwrap_err();
    assert_eq!(e.code(), "not_found");
}
