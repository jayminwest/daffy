//! Budget waits by path (daffy-8771, `fleetd/model-proxy.md`, "Budget
//! waits"): a child's own budget refusal is alerted and waits under its own
//! path, and one by an ancestor's cap is that ancestor's alert
//! (daffy-aaf7d5); its room is that of the budget that refused, and a hold
//! keeps it waiting, as a pause of the path or of an ancestor does
//! (daffy-15f2b1).

use super::attribution::{check_as, child};
use super::*;

/// A subagent of `pm` whose own budget is $1, with `auto`.
const LEAD: &str = "name = \"pm/lead\"\nidentity = \"x\"\nmodel = \"m4\"\nmax_tokens = 1000\n\
                    provider.upstream = \"anthropic\"\noperator.address = \"parent\"\n\
                    channels.enabled = [\"parent\"]\n[limits]\ndaily_cost = \"1\"\n\
                    budget_resume = \"auto\"\n";

/// A child's replica definition with no limits of its own.
const PLAIN: &str = "name = \"pm/lead\"\nidentity = \"x\"\nmodel = \"m4\"\nmax_tokens = 1000\n\
                     provider.upstream = \"anthropic\"\n";

fn pm() -> AgentName {
    AgentName::parse("pm").unwrap()
}

/// The row of a refused call of `path` at `step`.
fn call(fx: &Fx, path: &str, step: Seq, bytes: &[u8]) -> Call {
    Call {
        path: path.into(),
        step_id: step.get(),
        started_at: fx.clock.now(),
        model: "m4".into(),
        pinned: None,
        request_hash: Hash::of(bytes),
        bytes: 1,
        run: None,
    }
}

type WaitRow = (String, String, Option<String>);

fn waits(fx: &Fx) -> Vec<WaitRow> {
    let sql = "SELECT agent, code, budget FROM budget_waits ORDER BY agent";
    let mut stmt = fx.fleet.db().prepare(sql).unwrap();
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    rows.collect::<Result<_, _>>().unwrap()
}

fn wait(agent: &str, code: &str, budget: Option<&str>) -> WaitRow {
    (agent.to_owned(), code.to_owned(), budget.map(str::to_owned))
}

/// `(agent, op)` of each `command_queued`.
fn queued(fx: &Fx) -> Vec<(Option<String>, String)> {
    let events = fx.fleet.events(Seq(0), 100).unwrap();
    events
        .iter()
        .filter_map(|e| e.payload::<CommandQueued>().unwrap().map(|c| (e.agent.clone(), c.op)))
        .collect()
}

/// The `agent` of each `alert` row.
fn alerted(fx: &Fx) -> Vec<Option<String>> {
    let events = fx.fleet.events(Seq(0), 100).unwrap();
    events.iter().filter(|e| e.kind == "alert").map(|e| e.agent.clone()).collect()
}

#[test]
fn a_subagents_own_budget_alerts_waits_and_resumes_its_path_only() {
    let mut fx = fx();
    let parent = format!("{DEF}budget_resume = \"auto\"\n");
    definitions::add(&mut fx.fleet, pm(), &parent, "operator", "").unwrap();
    definitions::save_child(&mut fx.fleet, &pm(), "lead", LEAD).unwrap();
    let bytes = body("m4", 1000);
    let (mut lead, step, _dir) = child(&fx, "pm/lead", LEAD, &bytes);
    fx.spend("pm/lead", 1.0);
    let r = refused(check_as(&fx, &mut lead, "pm/lead", step, &bytes));
    assert_eq!((r.code, r.budget.as_deref(), r.auto_resume), (Code::Budget, Some("pm/lead"), true));
    assert!(r.message.starts_with("budget: agent pm/lead spent $1.00"), "{r:?}");
    let c = call(&fx, "pm/lead", step, &bytes);
    calls::refused(&mut fx.fleet, &c, 403, Some(&r)).unwrap();
    assert_eq!(alerted(&fx), [Some("pm/lead".to_owned())]);
    assert_eq!(waits(&fx), [wait("pm/lead", "budget", Some("pm/lead"))]);
    assert!(fx.resume_due().is_empty(), "not due yet");
    fx.clock.advance(Duration::from_hours(24));
    assert_eq!(fx.resume_due(), ["pm/lead"]);
    assert_eq!(queued(&fx), [(Some("pm/lead".to_owned()), "resume".to_owned())]);
    assert!(waits(&fx).is_empty(), "no wait left");
}

#[test]
fn a_child_refused_by_its_parents_budget_waits_for_the_parents_room_and_the_release() {
    let mut fx = fx();
    let auto = DEF.replace("daily_cost = \"5\"", "daily_cost = \"5\"\nbudget_resume = \"auto\"");
    definitions::add(&mut fx.fleet, pm(), &auto, "operator", "").unwrap();
    let bytes = body("m4", 1000);
    let (mut lead, step, _dir) = child(&fx, "pm/lead", PLAIN, &bytes);
    fx.spend("pm", 5.0);
    fx.clock.advance(Duration::from_hours(1));
    let r = refused(check_as(&fx, &mut lead, "pm/lead", step, &bytes));
    assert_eq!((r.budget.as_deref(), r.auto_resume), (Some("pm"), true), "{r:?}");
    let c = call(&fx, "pm/lead", step, &bytes);
    calls::refused(&mut fx.fleet, &c, 403, Some(&r)).unwrap();
    assert_eq!(alerted(&fx), [Some("pm".to_owned())], "the cap's alert, not the child's");
    assert_eq!(waits(&fx), [wait("pm/lead", "budget", Some("pm"))]);
    fx.fleet.db().execute("INSERT INTO holds VALUES ('pm', 1, 'r')", []).unwrap();
    fx.clock.advance(Duration::from_hours(23));
    assert!(fx.resume_due().is_empty(), "held");
    assert_eq!(waits(&fx).len(), 1);
    fx.fleet.db().execute("DELETE FROM holds", []).unwrap();
    assert_eq!(fx.resume_due(), ["pm/lead"]);
    assert_eq!(queued(&fx), [(Some("pm/lead".to_owned()), "resume".to_owned())]);
}

#[test]
fn a_subsessions_refusal_is_alerted_under_its_path_and_waits_for_nothing() {
    let mut fx = fx();
    let bytes = body("m4", 1000);
    let capped = format!("{PLAIN}[limits]\ndaily_cost = \"1\"\nbudget_resume = \"auto\"\n");
    let (mut sub, step, _dir) = child(&fx, "pm/sub-3", &capped, &bytes);
    fx.spend("pm/sub-3", 1.0);
    let r = refused(check_as(&fx, &mut sub, "pm/sub-3", step, &bytes));
    assert!(!r.auto_resume && r.message.contains("end_child"), "{r:?}");
    let c = call(&fx, "pm/sub-3", step, &bytes);
    calls::refused(&mut fx.fleet, &c, 403, Some(&r)).unwrap();
    assert_eq!(alerted(&fx), [Some("pm/sub-3".to_owned())]);
    assert!(waits(&fx).is_empty(), "no wait left");
}

#[test]
fn a_grandchilds_refusal_by_its_agents_cap_is_the_agents_alert() {
    let mut fx = fx();
    definitions::add(&mut fx.fleet, pm(), DEF, "operator", "").unwrap();
    let bytes = body("m4", 1000);
    let (mut sub, step, _dir) = child(&fx, "pm/lead/sub-7", PLAIN, &bytes);
    fx.spend("pm", 5.0);
    let r = refused(check_as(&fx, &mut sub, "pm/lead/sub-7", step, &bytes));
    assert_eq!(r.budget.as_deref(), Some("pm"), "{r:?}");
    let c = call(&fx, "pm/lead/sub-7", step, &bytes);
    calls::refused(&mut fx.fleet, &c, 403, Some(&r)).unwrap();
    assert_eq!(alerted(&fx), [Some("pm".to_owned())], "the cap's alert, not the grandchild's");
}

#[test]
fn a_wait_from_before_migration_2_is_its_agents_own_budget() {
    let mut fx = fx();
    definitions::add(&mut fx.fleet, pm(), DEF, "operator", "").unwrap();
    fx.spend("pm", 5.0);
    let old = "INSERT INTO budget_waits (agent, code, refused_at) VALUES ('pm', 'budget', 1)";
    fx.fleet.db().execute(old, []).unwrap();
    assert!(fx.resume_due().is_empty(), "not due yet");
    fx.clock.advance(Duration::from_hours(24));
    assert_eq!(fx.resume_due(), ["pm"]);
}

/// daffy-15f2b1: the operator's pause of the parent is no hold, and it
/// lives in the parent's log alone, so fleetd reads it in the parent's
/// replica. A child's own replica says nothing about it (here it is not
/// in fleetd's data directory at all), and the wait stays until the
/// parent resumes.
#[test]
fn a_paused_parent_keeps_its_childs_budget_wait_until_it_resumes() {
    let mut fx = fx();
    let auto = DEF.replace("daily_cost = \"5\"", "daily_cost = \"5\"\nbudget_resume = \"auto\"");
    definitions::add(&mut fx.fleet, pm(), &auto, "operator", "").unwrap();
    let bytes = body("m4", 1000);
    let (mut lead, step, _dir) = child(&fx, "pm/lead", PLAIN, &bytes);
    fx.spend("pm", 5.0);
    fx.clock.advance(Duration::from_hours(1));
    let r = refused(check_as(&fx, &mut lead, "pm/lead", step, &bytes));
    assert_eq!((r.budget.as_deref(), r.auto_resume), (Some("pm"), true), "{r:?}");
    let c = call(&fx, "pm/lead", step, &bytes);
    calls::refused(&mut fx.fleet, &c, 403, Some(&r)).unwrap();
    assert_eq!(waits(&fx), [wait("pm/lead", "budget", Some("pm"))]);
    fx.pause();
    fx.clock.advance(Duration::from_hours(23));
    assert!(fx.resume_due().is_empty(), "the parent is paused");
    assert_eq!(waits(&fx).len(), 1);
    // The same clock, once the parent runs: the wait was due all along.
    fx.resume();
    assert_eq!(fx.resume_due(), ["pm/lead"]);
    assert_eq!(queued(&fx), [(Some("pm/lead".to_owned()), "resume".to_owned())]);
    assert!(waits(&fx).is_empty(), "no wait left");
}

/// daffy-15f2b1: a paused path keeps its own wait too, so a budget
/// resume never undoes a pause (the kill switch's, say).
#[test]
fn a_paused_agent_keeps_its_own_budget_wait() {
    let mut fx = fx();
    let auto = DEF.replace("daily_cost = \"5\"", "daily_cost = \"5\"\nbudget_resume = \"auto\"");
    fx.load(&auto);
    definitions::add(&mut fx.fleet, pm(), &auto, "operator", "").unwrap();
    let bytes = body("m4", 1000);
    let step = fx.started(&bytes);
    fx.sync();
    fx.spend("pm", 5.0);
    let r = refused(fx.check(step, &bytes));
    assert_eq!((r.budget.as_deref(), r.auto_resume), (Some("pm"), true), "{r:?}");
    let c = call(&fx, "pm", step, &bytes);
    calls::refused(&mut fx.fleet, &c, 403, Some(&r)).unwrap();
    assert_eq!(waits(&fx), [wait("pm", "budget", Some("pm"))]);
    fx.pause();
    fx.clock.advance(Duration::from_hours(24));
    assert!(fx.resume_due().is_empty(), "paused");
    assert_eq!(waits(&fx).len(), 1);
    fx.resume();
    assert_eq!(fx.resume_due(), ["pm"]);
}
