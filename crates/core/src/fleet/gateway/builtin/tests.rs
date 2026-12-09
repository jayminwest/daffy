//! The built-in backend's catalog, parse, render and start upsert
//! (`fleetd/fleet-tools.md`, "Tests").

use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::FakeClock;
use crate::Seq;
use crate::fleet::gateway::{SCHEMA, ToolCatalogRefreshed, admin};
use crate::fleet::{BASE, FleetDb};

const WRITES: [&str; 5] = ["proc_run", "proc_cancel", "proc_save", "proc_revert", "proc_delete"];

#[test]
fn the_catalog_marks_only_the_five_procedure_writes_as_writes() {
    let tools = catalog();
    assert_eq!(tools.len(), 11);
    for t in &tools {
        assert_eq!(t.read_only, !WRITES.contains(&t.name.as_str()), "{}", t.name);
        assert_eq!(t.input_schema["type"], "object", "{}", t.name);
        assert_eq!(t.input_schema["additionalProperties"], false, "{}", t.name);
        assert_ne!(t.description, "");
        // Every tool parses with exactly its required fields.
        let mut args = serde_json::Map::new();
        for name in t.input_schema["required"].as_array().unwrap() {
            let name = name.as_str().unwrap();
            let ty = t.input_schema["properties"][name]["type"].as_str().unwrap();
            args.insert(name.into(), if ty == "integer" { json!(1) } else { json!("x") });
        }
        parse(&t.name, &json!(args)).unwrap();
    }
    let mut names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    names.dedup();
    assert_eq!(names.len(), 11);
}

#[test]
fn parse_gives_each_call_with_its_defaults() {
    assert_eq!(parse("status", &json!(null)), Ok(Call::Status { agent: None }));
    assert_eq!(
        parse("status", &json!({"agent": "pm"})),
        Ok(Call::Status { agent: Some("pm".into()) })
    );
    assert_eq!(parse("proc_list", &json!({})), Ok(Call::ProcList));
    assert_eq!(
        parse("proc_runs", &json!({"name": "nightly"})),
        Ok(Call::ProcRuns { name: Some("nightly".into()), status: None, limit: 20 })
    );
    assert_eq!(
        parse("proc_run", &json!({"name": "nightly"})),
        Ok(Call::ProcRun { name: "nightly".into(), args: json!({}) })
    );
    assert_eq!(
        parse("proc_run", &json!({"name": "nightly", "args": {"day": "2026-12-04"}})),
        Ok(Call::ProcRun { name: "nightly".into(), args: json!({"day": "2026-12-04"}) })
    );
    assert_eq!(
        parse("proc_save", &json!({"name": "n", "text": "t"})),
        Ok(Call::ProcSave { name: "n".into(), text: "t".into(), comment: String::new() })
    );
    assert_eq!(
        parse("proc_revert", &json!({"name": "n", "version": 2, "comment": "bad"})),
        Ok(Call::ProcRevert { name: "n".into(), version: 2, comment: "bad".into() })
    );
    assert_eq!(
        parse("proc_show", &json!({"name": "n", "version": null})),
        Ok(Call::ProcShow { name: "n".into(), version: None })
    );
    assert_eq!(
        parse("proc_delete", &json!({"name": "n"})),
        Ok(Call::ProcDelete { name: "n".into() })
    );
    assert_eq!(parse("proc_cancel", &json!({"run": 7})), Ok(Call::ProcCancel { run: 7 }));
    assert_eq!(parse("proc_run_status", &json!({"run": 7})), Ok(Call::ProcRunStatus { run: 7 }));
}

#[test]
fn a_bad_input_names_the_fix() {
    let err = |tool: &str, args: serde_json::Value| parse(tool, &args).unwrap_err();
    assert_eq!(err("status", json!({"agnt": "pm"})), "fleet.status takes agent; got agnt");
    assert_eq!(err("proc_list", json!({"x": 1})), "fleet.proc_list takes no field; got x");
    assert_eq!(err("children", json!({})), "fleet.children needs agent: The agent's name.");
    assert_eq!(
        err("proc_cancel", json!({"run": "7"})),
        "fleet.proc_cancel: run must be a whole number, 0 or more"
    );
    assert_eq!(
        err("proc_cancel", json!({"run": -1})),
        "fleet.proc_cancel: run must be a whole number, 0 or more"
    );
    assert_eq!(
        err("proc_run", json!({"name": "n", "args": [1]})),
        "fleet.proc_run: args must be a JSON object"
    );
    assert_eq!(
        err("proc_save", json!({"name": "n"})),
        "fleet.proc_save needs text: The whole file."
    );
    assert_eq!(
        err("proc_runs", json!({"limit": 201})),
        "limit 201 is over 200. Narrow the runs with name or status"
    );
    assert_eq!(err("status", json!([1])), "fleet.status takes a JSON object; fields: agent");
    assert!(
        err("alerts", json!({}))
            .starts_with("fleet has no tool alerts. Tools: status, children, proc_list")
    );
}

#[test]
fn render_gives_rfc3339_usd_and_no_email_and_leaves_user_data() {
    let got = render(json!({
        "runs": [{
            "run": 4,
            "actor": "dashboard:op@example.com",
            "queued_at": 1_793_628_000_000_i64,
            "ended_at": null,
            "cost_micros": 1_920_000,
            "input": {"created_at": 5, "by": "dashboard:x"},
            "result": {"cost_micros": 3},
        }],
        "next_fire": 1_793_628_000_000_i64,
        "version": {"saved_by": "agent:pm", "saved_at": 0},
        "lag": 175,
    }));
    assert_eq!(
        got,
        json!({
            "runs": [{
                "run": 4,
                "actor": "dashboard",
                "queued_at": "2026-11-02T14:00:00Z",
                "ended_at": null,
                "cost": "1.92",
                "input": {"created_at": 5, "by": "dashboard:x"},
                "result": {"cost_micros": 3},
            }],
            "next_fire": "2026-11-02T14:00:00Z",
            "version": {"saved_by": "agent:pm", "saved_at": "1970-01-01T00:00:00Z"},
            "lag": 175,
        })
    );
}

fn db() -> (tempfile::TempDir, FleetDb) {
    let dir = tempfile::tempdir().unwrap();
    let mut db =
        FleetDb::open(&dir.path().join("fleet.db"), Arc::new(FakeClock::default())).unwrap();
    db.migrate(&[BASE, SCHEMA]).unwrap();
    (dir, db)
}

#[test]
fn ensure_makes_the_backend_once_and_refreshes_at_each_start() {
    let (_dir, mut db) = db();
    let counts = ensure(&mut db).unwrap();
    assert_eq!(counts, Counts { tools: 11, added: 11, gone: 0 });
    assert_eq!(catalog::url(db.db(), NAME).unwrap().as_deref(), Some(URL));
    let run = catalog::entry(db.db(), "fleet.proc_run").unwrap().unwrap();
    assert_eq!((run.url.as_str(), run.read_only, run.gone_at), (URL, false, None));
    assert!(catalog::entry(db.db(), "fleet.status").unwrap().unwrap().read_only);
    let again = ensure(&mut db).unwrap();
    assert_eq!(again, Counts { tools: 11, added: 0, gone: 0 });
    let kinds: Vec<String> = db.events(Seq(0), 100).unwrap().into_iter().map(|e| e.kind).collect();
    assert_eq!(kinds, ["tool_backend_added", "tool_catalog_refreshed", "tool_catalog_refreshed"]);
    let last = db.events(Seq(0), 100).unwrap().pop().unwrap();
    assert_eq!(last.actor, "fleetd");
    assert_eq!(last.payload::<ToolCatalogRefreshed>().unwrap().unwrap().backend, "fleet");
}

#[test]
fn ensure_takes_over_an_operators_backend_named_fleet_and_rm_is_refused() {
    let (_dir, mut db) = db();
    let theirs = Tool {
        name: "old".into(),
        description: "An MCP tool.".into(),
        input_schema: json!({"type": "object"}),
        read_only: true,
    };
    db.transaction(|tx| {
        catalog::add_backend(tx, NAME, "https://fleet.int.exe.xyz/mcp", &Actor::Operator)?;
        catalog::refreshed(tx, NAME, &[theirs], &Actor::Operator)
    })
    .unwrap();
    let counts = ensure(&mut db).unwrap();
    assert_eq!(counts, Counts { tools: 11, added: 11, gone: 1 });
    assert!(catalog::entry(db.db(), "fleet.old").unwrap().unwrap().gone_at.is_some());
    assert_eq!(catalog::url(db.db(), NAME).unwrap().as_deref(), Some(URL));
    let e = admin::remove(&mut db, NAME, &Actor::Operator).unwrap_err();
    assert_eq!(e.code(), "conflict");
    assert_eq!(e.to_string(), "fleet is built in: it cannot be removed");
    assert_eq!(
        e.hint().as_deref(),
        Some("revoke its grants instead: daffy tools revoke <agent> 'fleet.*'")
    );
    assert_eq!(catalog::url(db.db(), NAME).unwrap().as_deref(), Some(URL), "the row stays");
    // A removed row comes back at the next start.
    db.db().execute("UPDATE tool_backends SET removed_at = 1 WHERE name = 'fleet'", []).unwrap();
    ensure(&mut db).unwrap();
    assert_eq!(catalog::url(db.db(), NAME).unwrap().as_deref(), Some(URL));
}
