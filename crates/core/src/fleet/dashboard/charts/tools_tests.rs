//! The steps-by-model, last-calls, tool-step, gateway-call and per-child
//! reads on real stores.

use rusqlite::params;
use serde_json::json;

use super::tests::{TODAY, at, call, now, window};
use super::*;
use crate::children::{ChildContext, ChildPath, Kind};
use crate::context::tests::Fx;
use crate::fleet::FleetDb;
use crate::fleet::dashboard::fixture::{fleet_db, replica_fx};
use crate::fleet::supervision::children::Child;
use crate::log::payloads::{
    EffectPolicy, Outcome, OutputBody, StepCompleted, StepKind, StepOutput, StepStarted, ToolCall,
    ToolOutput,
};
use crate::log::{EventKind, StepLink};
use crate::{Seq, Timestamp};

fn on(db: &FleetDb, model: &str, step: i64, status: Option<i64>, refused: Option<&str>) {
    call(db, "a", at(TODAY, 1) + step, step, status, refused);
    db.db()
        .execute("UPDATE model_calls SET model = ?1 WHERE id = last_insert_rowid()", [model])
        .unwrap();
}

#[test]
fn steps_by_model_count_a_step_once_and_fail_it_only_when_no_call_got_a_2xx() {
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    on(&db, "opus", 1, Some(200), None);
    on(&db, "opus", 2, Some(529), None);
    on(&db, "opus", 2, Some(200), None);
    on(&db, "opus", 3, Some(500), None);
    on(&db, "haiku", 4, None, Some("budget"));
    on(&db, "haiku", 5, None, None);
    // A request refused whose body named no model is no model's step.
    on(&db, "", 6, None, Some("budget"));
    call(&db, "a/c1", at(TODAY, 1), 9, Some(200), None);
    call(&db, "a", at(TODAY - 20, 1), 10, Some(200), None);
    let rows = steps_by_model(db.db(), "a", window(14)).unwrap();
    let got: Vec<(&str, u64, u64)> =
        rows.iter().map(|r| (r.name.as_str(), r.ok, r.failed)).collect();
    assert_eq!(got, [("opus", 2, 1), ("haiku", 0, 1)]);
    assert_eq!(rows[0].total(), 3);
    assert_eq!(steps_by_model(db.db(), "b", window(14)).unwrap(), []);
}

#[test]
fn last_calls_are_the_calls_table_oldest_first_with_the_failed_ones_marked() {
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    for i in 0..55 {
        call(&db, "a", at(TODAY - 30, 1) + i, i, Some(if i == 54 { 500 } else { 200 }), None);
    }
    call(&db, "a/c1", at(TODAY, 1), 1, Some(200), None);
    let calls = last_calls(db.db(), "a").unwrap();
    assert_eq!(calls.len(), 50);
    assert_eq!((calls[0].step_id, calls[49].step_id), (Seq(5), Seq(54)));
    assert_eq!((calls[48].failed(), calls[49].failed()), (false, true));
}

fn tool_step(fx: &mut Fx, ms: i64, tool: &str, outcome: Option<Outcome>) {
    fx.clock.set(Timestamp::from_millis(ms));
    let call = ToolCall { model_step: Seq(1), tool_use_id: "t".into() };
    let s = StepStarted {
        kind: StepKind::Tool { name: tool.into(), call },
        input: json!({}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    let id = fx.append(EventKind::StepStarted(s), StepLink::This);
    let Some(outcome) = outcome else { return };
    let out = ToolOutput {
        body: OutputBody::Text { text: "x".into() },
        is_error: outcome != Outcome::Ok,
        view: None,
        blocked_by: None,
    };
    let done =
        StepCompleted { outcome, output: StepOutput::Tool(out), duration_ms: 1, verified: false };
    fx.append(EventKind::StepCompleted(done), StepLink::Of(id));
}

#[test]
fn tool_steps_are_the_completed_steps_of_the_window_by_tool() {
    let mut fx = replica_fx();
    for _ in 0..3 {
        tool_step(&mut fx, at(TODAY, 1), "bash", Some(Outcome::Ok));
    }
    tool_step(&mut fx, at(TODAY, 2), "bash", Some(Outcome::Error));
    tool_step(&mut fx, at(TODAY, 3), "read", Some(Outcome::Blocked));
    tool_step(&mut fx, at(TODAY, 4), "read", None);
    tool_step(&mut fx, at(TODAY - 30, 4), "web", Some(Outcome::Ok));
    let rows = tool_steps(fx.store.db(), window(14)).unwrap();
    let got: Vec<(&str, u64, u64)> =
        rows.iter().map(|r| (r.name.as_str(), r.ok, r.failed)).collect();
    assert_eq!(got, [("bash", 3, 1), ("read", 0, 1)]);
}

#[test]
fn gateway_calls_are_the_answered_calls_of_the_path_by_tool() {
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    let row = |key: &str, agent: &str, ms: i64, tool: &str, outcome: Option<&str>| {
        db.db()
            .execute(
                "INSERT INTO gateway_calls (key, agent, step_id, n, tool, args_hash, started_at, state, outcome)
                 VALUES (?1, ?2, 1, 1, ?3, 'h', ?4, ?5, ?6)",
                params![key, agent, tool, ms, if outcome.is_some() { "done" } else { "sent" }, outcome],
            )
            .unwrap();
    };
    row("1", "a", at(TODAY, 1), "github.issue", Some("ok"));
    row("2", "a", at(TODAY, 2), "github.issue", Some("tool_error"));
    row("3", "a", at(TODAY, 3), "linear.get", Some("ok"));
    row("4", "a", at(TODAY, 3), "linear.get", Some("ok"));
    row("5", "a", at(TODAY, 4), "linear.get", None);
    row("6", "a/c1", at(TODAY, 4), "linear.get", Some("ok"));
    row("7", "a", at(TODAY - 30, 4), "github.issue", Some("ok"));
    let rows = gateway_calls(db.db(), "a", window(14)).unwrap();
    let got: Vec<(&str, u64, u64)> =
        rows.iter().map(|r| (r.name.as_str(), r.ok, r.failed)).collect();
    assert_eq!(got, [("github.issue", 1, 1), ("linear.get", 2, 0)]);
}

fn child(n: u64, status: &str, ended: bool) -> Child {
    let root = ChildPath::parse("pm").unwrap();
    let (path, kind) = if status == "idle" {
        (root.subagent(&format!("s{n}")).unwrap(), Kind::Subagent)
    } else {
        (root.subsession(Seq(n)).unwrap(), Kind::Subsession)
    };
    Child {
        path,
        kind,
        context: (kind == Kind::Subsession).then_some(ChildContext::Fresh),
        status: status.into(),
        model: None,
        upstream: None,
        started_at: Timestamp::from_millis(i64::try_from(n).unwrap() * 1000),
        ended_at: ended.then(now),
        steps: n * 2,
        cost_micros: 0,
        worktree: None,
    }
}

#[test]
fn steps_per_child_are_the_tables_first_rows_in_its_order_with_a_mark_unless_done() {
    // The table's order: running first, then the rest newest first.
    let mut rows =
        vec![child(41, "running", false), child(42, "idle", false), child(40, "failed", true)];
    rows.extend((1..=33).rev().map(|n| child(n, "done", true)));
    let cols = steps_per_child(&rows);
    assert_eq!(cols.len(), CHILDREN);
    assert_eq!((cols[0].steps, cols[3].steps, cols[29].steps), (2 * 41, 2 * 33, 2 * 7));
    let marks: Vec<bool> = cols[..4].iter().map(|c| c.marked).collect();
    assert_eq!(marks, [false, false, true, false]);
    assert_eq!(cols[1].path, ChildPath::parse("pm").unwrap().subagent("s42").unwrap());
    assert_eq!(steps_per_child(&[]), []);
}
