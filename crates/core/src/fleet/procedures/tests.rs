use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::fleet::{Actor, AgentName, BASE, DB, FleetDb, definitions};
use crate::procedure::Target;
use crate::procedure::journal::{Call as Reported, CallKind, Outcome, RunId};
use crate::procedure::runs::{self, NewRun};
use crate::slack::tables::{self as slack, App, AppState};
use crate::{Clock, FakeClock, Seq, Timestamp};

const PM_DEF: &str =
    "name = \"pm\"\nidentity = \"you plan\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";

fn text(name: &str, extra: &str) -> String {
    format!(
        "// {name}\nexport const meta = {{ name: \"{name}\", {extra} }};\n\
         export default async function (input) {{ return 1; }}\n"
    )
}

fn db(dir: &std::path::Path) -> FleetDb {
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut db = FleetDb::open(&dir.join(DB), clock).unwrap();
    db.migrate(&[BASE, definitions::SCHEMA, SCHEMA, runs::SCHEMA, slack::SCHEMA]).unwrap();
    definitions::add(&mut db, AgentName::parse("pm").unwrap(), PM_DEF, "operator", "").unwrap();
    db
}

fn rows(db: &FleetDb) -> i64 {
    db.db().query_row("SELECT COUNT(*) FROM procedure_versions", [], |r| r.get(0)).unwrap()
}

fn fields(e: &ProcedureError) -> Vec<String> {
    match e {
        ProcedureError::Invalid { errors } => errors.iter().map(|e| e.field.clone()).collect(),
        other => panic!("not invalid: {other}"),
    }
}

fn saved_events(db: &FleetDb) -> Vec<(String, ProcedureSaved)> {
    db.events(Seq(0), 100)
        .unwrap()
        .into_iter()
        .filter_map(|e| e.payload::<ProcedureSaved>().unwrap().map(|p| (e.actor.clone(), p)))
        .collect()
}

#[test]
fn the_schema_only_adds() {
    assert_eq!(SCHEMA.non_additive(), None);
}

#[test]
fn add_two_pushes_and_a_revert_give_versions_1_to_4() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let rules = Rules::default();
    let (v1, v2, v3) = (
        text("nightly", ""),
        text("nightly", "description: \"two\""),
        text("nightly", "on_lost: \"fail\""),
    );
    let op = Actor::Operator;
    assert_eq!(add(&mut db, "nightly", &v1, &op, "first", &rules).unwrap().version.head.version, 1);
    assert_eq!(save(&mut db, "nightly", &v2, &op, "", &rules).unwrap().version.head.version, 2);
    let agent = Actor::Agent(AgentName::parse("pm").unwrap());
    let s3 = save(&mut db, "nightly", &v3, &agent, "", &rules).unwrap();
    assert_eq!((s3.version.head.version, s3.version.head.saved_by.as_str()), (3, "agent:pm"));
    let r = revert(&mut db, "nightly", 1, &op, "back", &rules).unwrap();
    assert!(r.added);
    assert_eq!(r.version.head.version, 4);
    assert_eq!(r.version.head.saved_by, REVERT);
    assert_eq!(r.version.text, v1);
    assert_eq!(r.version.head.sha256, get(db.db(), "nightly", 1).unwrap().head.sha256);
    // The text is kept byte for byte; its meta with the defaults.
    let latest = latest(db.db(), "nightly").unwrap();
    assert_eq!(latest.text, v1);
    assert_eq!(latest.meta.limits.max_calls, 200);
    assert_eq!(latest.meta.notify.failed, vec![Target::Operator]);
    let log: Vec<u64> = list(db.db(), "nightly").unwrap().iter().map(|v| v.version).collect();
    assert_eq!(log, [1, 2, 3, 4]);
    assert!(list(db.db(), "nightly").unwrap()[0].label().starts_with("v1 (sha256:"));
    let events: Vec<(String, u64)> =
        saved_events(&db).into_iter().map(|(a, p)| (a, p.version)).collect();
    assert_eq!(
        events,
        [
            ("operator".into(), 1),
            ("operator".into(), 2),
            ("agent:pm".into(), 3),
            ("operator".into(), 4)
        ]
    );
}

#[test]
fn an_equal_text_adds_no_row_and_no_event() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let t = text("a", "");
    add(&mut db, "a", &t, &Actor::Operator, "", &Rules::default()).unwrap();
    let again = save(&mut db, "a", &t, &Actor::Operator, "", &Rules::default()).unwrap();
    assert!(!again.added);
    assert_eq!(again.version.head.version, 1);
    assert_eq!(rows(&db), 1);
    assert_eq!(saved_events(&db).len(), 1);
}

#[test]
fn a_meta_name_that_differs_names_both_and_adds_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let e = add(&mut db, "b", &text("a", ""), &Actor::Operator, "", &Rules::default()).unwrap_err();
    assert_eq!(e.code(), "invalid");
    let msg = e.to_string();
    assert!(msg.contains("meta.name: 2:29: is \"a\", but the procedure is \"b\""), "{msg}");
    assert_eq!(rows(&db), 0);
    assert!(matches!(latest(db.db(), "b"), Err(ProcedureError::NotFound { .. })));
}

#[test]
fn a_header_that_is_not_a_literal_is_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let e = add(
        &mut db,
        "a",
        &text("a", "limits: { paralel: 2 }"),
        &Actor::Operator,
        "",
        &Rules::default(),
    )
    .unwrap_err();
    assert_eq!(fields(&e), ["limits.paralel"]);
    assert!(e.to_string().contains("did you mean limits.parallel?"));
    let e = add(
        &mut db,
        "a",
        "export const meta = { name: NAME };",
        &Actor::Operator,
        "",
        &Rules::default(),
    )
    .unwrap_err();
    assert!(e.to_string().contains("meta must be a literal"), "{e}");
    assert_eq!(e.hint().as_deref(), Some("fix each field above, then save again"));
    assert_eq!(rows(&db), 0);
}

#[test]
fn a_script_that_does_not_compile_is_refused_with_the_meta_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let by = Actor::Operator;
    let broken = "// a\nexport const meta = { name: \"a\", vm: { size: \"huge\" } };\n\
                  export default async function (input) {\n  return {;\n}\n";
    let e = add(&mut db, "a", broken, &by, "", &Rules::default()).unwrap_err();
    assert_eq!(fields(&e), ["vm.size", "script"]);
    assert!(e.to_string().contains("\nscript: 4:11: SyntaxError"), "{e}");
    add(&mut db, "a", &text("a", ""), &by, "", &Rules::default()).unwrap();
    let none = "export const meta = { name: \"a\" };\nexport const x = 1;\n";
    let e = save(&mut db, "a", none, &by, "", &Rules::default()).unwrap_err();
    assert!(e.to_string().contains("script: 2:20: the script has no default export"), "{e}");
    assert_eq!(rows(&db), 1);
}

#[test]
fn the_fleet_rules_and_its_agents_are_checked_together() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let rules = Rules {
        sizes: vec!["default".into(), "large".into()],
        max_timeout: Duration::from_mins(30),
        max_file: 4096,
    };
    let t = text(
        "a",
        "vm: { size: \"huge\" }, limits: { timeout: \"1h\" }, trigger: { agents: [\"pm\", \"ghost\"], \
         slack: [{ agent: \"nobody\", channel: \"C1\" }] }, notify: { succeeded: [\"agent:pm\", \"agent:gone\"] }",
    );
    let e = add(&mut db, "a", &t, &Actor::Operator, "", &rules).unwrap_err();
    assert_eq!(
        fields(&e),
        [
            "vm.size",
            "limits.timeout",
            "trigger.agents[1]",
            "trigger.slack[0].agent",
            "notify.succeeded[1]"
        ]
    );
    let msg = e.to_string();
    assert!(msg.contains("Valid: default, large."), "{msg}");
    assert!(msg.contains("1h is over the fleet's maxTimeout. Valid: at most 30m."), "{msg}");
    let big = format!("{}{}", text("a", ""), "/".repeat(5000));
    let e = add(&mut db, "a", &big, &Actor::Operator, "", &rules).unwrap_err();
    assert!(e.to_string().contains("over the fleet's maxFile. Valid: at most 4096 bytes."), "{e}");
    assert_eq!(rows(&db), 0);
}

#[test]
fn not_found_conflict_and_their_hints() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let r = Rules::default();
    let e = save(&mut db, "a", &text("a", ""), &Actor::Operator, "", &r).unwrap_err();
    assert_eq!(
        (e.code(), e.hint().unwrap()),
        ("not_found", "add it with 'daffy proc add a <file>'".into())
    );
    add(&mut db, "a", &text("a", ""), &Actor::Operator, "", &r).unwrap();
    let e = add(&mut db, "a", &text("a", ""), &Actor::Operator, "", &r).unwrap_err();
    assert_eq!(e.code(), "conflict");
    let e = revert(&mut db, "a", 7, &Actor::Operator, "", &r).unwrap_err();
    assert_eq!(e.code(), "not_found");
    assert!(e.hint().unwrap().contains("daffy proc log a"));
}

#[test]
fn a_revert_is_checked_against_the_fleet_as_it_is_now() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let v1 = text("a", "vm: { size: \"large\" }");
    let wide = Rules { sizes: vec!["default".into(), "large".into()], ..Rules::default() };
    add(&mut db, "a", &v1, &Actor::Operator, "", &wide).unwrap();
    save(&mut db, "a", &text("a", ""), &Actor::Operator, "", &wide).unwrap();
    let e = revert(&mut db, "a", 1, &Actor::Operator, "", &Rules::default()).unwrap_err();
    assert_eq!(fields(&e), ["vm.size"]);
    assert_eq!(rows(&db), 2);
}

fn events_of(db: &FleetDb) -> Vec<String> {
    let all = db.events(Seq(0), 100).unwrap().into_iter().map(|e| e.kind);
    all.filter(|k| k.starts_with("procedure_")).collect()
}

#[test]
fn rm_keeps_the_rows_refuses_writes_and_add_brings_it_back_with_its_next_version() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let (r, op) = (Rules::default(), Actor::Operator);
    add(&mut db, "a", &text("a", ""), &op, "", &r).unwrap();
    save(&mut db, "a", &text("a", "description: \"two\""), &op, "", &r).unwrap();
    remove(&mut db, "a", &op).unwrap();
    assert_eq!(procedures(db.db(), Timestamp(0)).unwrap().len(), 0);
    assert_eq!(list(db.db(), "a").unwrap().len(), 2, "the versions stay readable");
    let e = save(&mut db, "a", &text("a", "on_lost: \"fail\""), &op, "", &r).unwrap_err();
    assert_eq!(
        (e.code(), e.hint().unwrap()),
        ("not_found", "add it again with 'daffy proc add a <file>'".into())
    );
    assert_eq!(revert(&mut db, "a", 1, &op, "", &r).unwrap_err().code(), "not_found");
    assert_eq!(remove(&mut db, "a", &op).unwrap_err().code(), "not_found");
    assert_eq!(set_enabled(&mut db, "a", false, &op).unwrap_err().code(), "not_found");

    let back = add(&mut db, "a", &text("a", ""), &op, "again", &r).unwrap();
    assert_eq!((back.added, back.version.head.version), (true, 3));
    assert_eq!(procedures(db.db(), Timestamp(0)).unwrap()[0].version.version, 3);
    remove(&mut db, "a", &op).unwrap();
    // Equal to the latest: back, with no new row.
    let same = add(&mut db, "a", &text("a", ""), &op, "", &r).unwrap();
    assert_eq!((same.added, same.version.head.version), (false, 3));
    assert_eq!(
        events_of(&db),
        [
            "procedure_saved",
            "procedure_saved",
            "procedure_deleted",
            "procedure_restored",
            "procedure_saved",
            "procedure_deleted",
            "procedure_restored"
        ]
    );
}

fn queue(db: &mut FleetDb, procedure: &str) -> RunId {
    let run = NewRun {
        procedure: procedure.into(),
        version: 1,
        trigger: "manual".into(),
        actor: "operator".into(),
        input: serde_json::json!({"args": {}}),
        seed: [1; 32],
        depth: 0,
        fork_of: None,
    };
    db.transaction(|tx| Ok(runs::insert(tx, &run).unwrap())).unwrap()
}

fn set_status(db: &FleetDb, run: RunId, status: &str) {
    let id = i64::try_from(run.0).unwrap();
    db.db()
        .execute("UPDATE runs SET status = ?2 WHERE id = ?1", rusqlite::params![id, status])
        .unwrap();
}

#[test]
fn rm_waits_for_every_run_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    add(&mut db, "a", &text("a", ""), &Actor::Operator, "", &Rules::default()).unwrap();
    let (r1, r2) = (queue(&mut db, "a"), queue(&mut db, "a"));
    set_status(&db, r1, "succeeded");
    let e = remove(&mut db, "a", &Actor::Operator).unwrap_err();
    assert_eq!(e.code(), "conflict");
    assert!(e.to_string().ends_with(&format!(": {r2}")), "{e}");
    assert!(e.hint().unwrap().contains("daffy proc runs a"));
    set_status(&db, r2, "cancelled");
    remove(&mut db, "a", &Actor::Operator).unwrap();
}

#[test]
fn enable_and_disable_append_an_event_only_on_a_change() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let op = Actor::Operator;
    add(&mut db, "a", &text("a", ""), &op, "", &Rules::default()).unwrap();
    assert!(!set_enabled(&mut db, "a", true, &op).unwrap());
    assert!(set_enabled(&mut db, "a", false, &op).unwrap());
    assert!(!set_enabled(&mut db, "a", false, &op).unwrap());
    assert!(!procedures(db.db(), Timestamp(0)).unwrap()[0].enabled);
    assert!(set_enabled(&mut db, "a", true, &op).unwrap());
    assert_eq!(events_of(&db), ["procedure_saved", "procedure_disabled", "procedure_enabled"]);
    assert_eq!(set_enabled(&mut db, "b", true, &op).unwrap_err().code(), "not_found");
}

#[test]
fn a_slack_trigger_needs_the_agent_s_registered_app() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let t = text("a", "trigger: { slack: [{ agent: \"pm\", channel: \"C1\" }] }");
    let e = add(&mut db, "a", &t, &Actor::Operator, "", &Rules::default()).unwrap_err();
    assert_eq!(fields(&e), ["trigger.slack[0].agent"]);
    assert!(e.to_string().contains("\"pm\" has no registered Slack app"), "{e}");
    let app = App {
        agent: "pm".into(),
        app_id: "A1".into(),
        client_id: "c".into(),
        client_secret: "s".into(),
        signing_secret: "g".into(),
        bot_user_id: None,
        installed_by: None,
        state: AppState::Created,
    };
    slack::insert_app(db.db(), &app).unwrap();
    assert_eq!(
        add(&mut db, "a", &t, &Actor::Operator, "", &Rules::default()).unwrap_err().code(),
        "invalid"
    );
    slack::set_registered(db.db(), "pm").unwrap();
    add(&mut db, "a", &t, &Actor::Operator, "", &Rules::default()).unwrap();
}

#[test]
fn ls_runs_and_a_run_s_journal() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let (r, op) = (Rules::default(), Actor::Operator);
    add(&mut db, "b", &text("b", "trigger: { url: true, agents: [\"pm\"] }"), &op, "", &r).unwrap();
    add(&mut db, "a", &text("a", "description: \"first\""), &op, "", &r).unwrap();
    let (r1, r2) = (queue(&mut db, "a"), queue(&mut db, "b"));
    set_status(&db, r1, "succeeded");
    let ls = procedures(db.db(), Timestamp(0)).unwrap();
    let names: Vec<&str> = ls.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["a", "b"]);
    assert_eq!((ls[0].description.as_str(), ls[0].last_run.as_ref().unwrap().run), ("first", r1.0));
    assert_eq!(ls[1].triggers, ["agent", "url"]);
    assert!(ls[0].label.starts_with("v1 (sha256:"));

    let all = RunFilter { procedure: None, status: None, limit: 10 };
    let ids: Vec<u64> = runs(db.db(), &all).unwrap().iter().map(|r| r.run).collect();
    assert_eq!(ids, [r2.0, r1.0], "newest first");
    let queued = RunFilter { status: Some("queued".into()), ..all.clone() };
    assert_eq!(runs(db.db(), &queued).unwrap()[0].run, r2.0);
    let one = RunFilter { limit: 1, ..all.clone() };
    assert_eq!(runs(db.db(), &one).unwrap().len(), 1);
    let ghost = RunFilter { procedure: Some("ghost".into()), ..all };
    assert_eq!(runs(db.db(), &ghost).unwrap_err().code(), "not_found");

    let call = Reported::new(1, CallKind::Step, "fetch", serde_json::json!({"x": 1}));
    db.transaction(|tx| {
        runs::report(tx, r2, 1, 1, &call, 10).unwrap();
        runs::complete(tx, r2, 1, 1, &Outcome::Ok, Some(&serde_json::json!(5))).unwrap();
        Ok(())
    })
    .unwrap();
    let calls = journal(db.db(), r2.0).unwrap();
    assert_eq!(calls.len(), 1);
    let c = &calls[0];
    assert_eq!((c.kind.as_str(), c.name.as_str(), c.state.as_str()), ("step", "fetch", "done"));
    assert_eq!((c.outcome.as_deref(), c.result.clone()), (Some("ok"), Some(serde_json::json!(5))));
    assert_eq!(run(db.db(), r2.0).unwrap().procedure, "b");
    let e = run(db.db(), 99).unwrap_err();
    assert_eq!((e.code(), e.to_string()), ("not_found", "no run 99".into()));
}

#[test]
fn meta_fields_names_each_changed_leaf_and_a_list_as_one() {
    let a = crate::procedure::parse(&text("a", "")).unwrap().meta;
    let b = crate::procedure::parse(&text(
        "a",
        "limits: { timeout: \"2h\" }, trigger: { schedule: [{ cron: \"0 * * * *\" }] }",
    ))
    .unwrap()
    .meta;
    assert_eq!(meta_fields(&a, &b), ["limits.timeout", "trigger.schedule"]);
    assert_eq!(meta_fields(&a, &a), Vec::<String>::new());
}

/// The project's own procedure (`procedures/nightly-review.js`) passes
/// the save checks as it is in the repo: a change that breaks its meta
/// or its script fails here, not at `daffy proc add` on the fleet VM.
#[test]
fn the_project_s_nightly_review_passes_the_save_checks() {
    const TEXT: &str = include_str!("../../../../../procedures/nightly-review.js");
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let pm = AgentName::parse("daffy-pm").unwrap();
    definitions::add(
        &mut db,
        pm.clone(),
        &PM_DEF.replace("\"pm\"", "\"daffy-pm\""),
        "operator",
        "",
    )
    .unwrap();
    let saved = add(&mut db, "nightly-review", TEXT, &Actor::Operator, "", &Rules::default())
        .unwrap_or_else(|e| panic!("{e}: {e:?}"));
    let meta = &saved.version.meta;
    assert_eq!(
        meta.trigger.agents,
        std::slice::from_ref(&pm),
        "daffy-pm may start it with fleet.proc_run"
    );
    assert_eq!(meta.trigger.schedule[0].cron, "0 3 * * *");
    assert_eq!(meta.notify.succeeded, [Target::Agent(pm)]);
    assert_eq!(meta.notify.failed, [Target::Operator]);
    assert!(!TEXT.contains("list_issues"), "issues live in seeds, not on GitHub");
}
