//! `core/children.md`, "Subagents" (A9, A21, A24) and M7: a subagent's
//! definition is versioned under `<agent>/<name>`, saved by its parent, and
//! checked against the parent's running definition on every save.

use std::sync::Arc;

use super::*;
use crate::children::ChildPath;
use crate::fleet::{AgentName, BASE, DB, FleetDb};
use crate::log::payloads::DefinitionLoaded;
use crate::log::{EventKind, NewEvent, Store};
use crate::{Clock, FakeClock};

const PARENT: &str = r#"name = "pm"
identity = "You plan."
model = "m"
provider.upstream = "anthropic"
[tools]
enabled = ["read", "write", "bash"]
[limits]
daily_cost = "10"
[children]
models = ["m", "cheap"]
"#;

fn lead(model: &str, tools: &str) -> String {
    format!(
        "name = \"pm/lead\"\nidentity = \"You lead.\"\nmodel = \"{model}\"\n\
         provider.upstream = \"anthropic\"\noperator.address = \"parent\"\n\
         channels.enabled = [\"parent\"]\ntools.enabled = [{tools}]\n\
         limits.daily_cost = \"2\"\nchildren.models = [\"m\"]\n"
    )
}

fn pm() -> AgentName {
    AgentName::parse("pm").unwrap()
}

fn path(p: &str) -> ChildPath {
    ChildPath::parse(p).unwrap()
}

fn db(dir: &std::path::Path) -> FleetDb {
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut db = FleetDb::open(&dir.join(DB), clock).unwrap();
    db.migrate(&[BASE, SCHEMA]).unwrap();
    add(&mut db, pm(), PARENT, "operator", "").unwrap();
    db
}

fn fields(e: &DefError) -> Vec<String> {
    match e {
        DefError::Invalid { errors } => errors.iter().map(|e| e.field.clone()).collect(),
        other => panic!("not invalid: {other}"),
    }
}

#[test]
fn a_parent_saves_its_subagent_as_versions_of_agent_slash_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let text = lead("cheap", "\"read\"");
    let first = save_child(&mut db, &pm(), "lead", &text).unwrap();
    assert!(first.added);
    assert_eq!(first.version.meta.agent, path("pm/lead"));
    assert_eq!((first.version.meta.version, first.version.meta.saved_by.as_str()), (1, "agent:pm"));
    let parent: Option<String> = db
        .db()
        .query_row("SELECT parent FROM agents WHERE name = 'pm/lead'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(parent.as_deref(), Some("pm"));
    assert!(!save_child(&mut db, &pm(), "lead", &text).unwrap().added, "same text, no row");
    let next = save_child(&mut db, &pm(), "lead", &lead("m", "\"read\", \"bash\"")).unwrap();
    assert_eq!(next.version.meta.version, 2);
    assert_eq!(latest(db.db(), path("pm/lead")).unwrap(), next.version);
    let log: Vec<u64> = list(db.db(), path("pm/lead")).unwrap().iter().map(|m| m.version).collect();
    assert_eq!(log, [1, 2]);
    assert_eq!(crate::fleet::supervision::agents(db.db()).unwrap(), ["pm"], "a child is no agent");
}

#[test]
fn a_save_beyond_the_parent_names_each_field_and_adds_no_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let e = save_child(&mut db, &pm(), "lead", &lead("big", "\"read\", \"send\"")).unwrap_err();
    assert_eq!(e.code(), "invalid");
    assert_eq!(fields(&e), ["tools.enabled", "model"]);
    let DefError::Invalid { errors } = &e else { unreachable!() };
    let model = errors[1].to_string();
    assert!(model.contains("\"big\"") && model.contains("[\"m\", \"cheap\"]"), "{model}");
    // An operator save of the same path runs the same check.
    let by_operator = add(&mut db, path("pm/lead"), &lead("big", "\"read\""), "operator", "");
    assert_eq!(fields(&by_operator.unwrap_err()), ["model"]);
    let rows: i64 = db
        .db()
        .query_row("SELECT COUNT(*) FROM definition_versions WHERE agent = 'pm/lead'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn a_name_that_is_no_subagents_names_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    for name in ["sub-1", "Lead", "a/b", ""] {
        let e = save_child(&mut db, &pm(), name, &lead("m", "\"read\"")).unwrap_err();
        assert_eq!(fields(&e), ["name"], "{name}");
    }
    let e = add(&mut db, path("pm/sub-3"), PARENT, "operator", "").unwrap_err();
    assert_eq!(fields(&e), ["name"]);
    assert!(e.to_string().contains("subsession"), "{e}");
}

#[test]
fn a_child_of_an_agent_not_in_agents_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let ops = AgentName::parse("ops").unwrap();
    let text = lead("m", "\"read\"").replace("pm/lead", "ops/lead");
    let e = save_child(&mut db, &ops, "lead", &text).unwrap_err();
    assert_eq!(e.code(), "not_found", "{e}");
    assert!(e.to_string().contains("ops"), "{e}");
}

#[test]
fn the_parents_running_definition_wins_over_its_latest_version() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db(dir.path());
    let big = lead("big", "\"read\"");
    assert!(save_child(&mut db, &pm(), "lead", &big).is_err(), "the latest has no big");
    let file = crate::replica::file(dir.path(), "pm");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut replica = Store::create(&file, "pm", Arc::new(FakeClock::default())).unwrap();
    let running = PARENT.replace("[\"m\", \"cheap\"]", "[\"m\", \"big\"]");
    let loaded = DefinitionLoaded { version: "v9".into(), text: running };
    replica.append(NewEvent::new(EventKind::DefinitionLoaded(loaded))).unwrap();
    assert_eq!(save_child(&mut db, &pm(), "lead", &big).unwrap().version.meta.version, 1);
    let e = save_child(&mut db, &pm(), "lead", &lead("cheap", "\"read\"")).unwrap_err();
    assert_eq!(fields(&e), ["model"], "the running definition has no cheap");
}
