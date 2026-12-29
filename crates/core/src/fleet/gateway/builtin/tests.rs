//! The built-in backend's catalog, parse, render and start upsert
//! (`fleetd/fleet-tools.md`, "Tests").

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::fleet::gateway::{SCHEMA, ToolCatalogRefreshed, admin};
use crate::fleet::{BASE, FleetDb};
use crate::{FakeClock, Seq, Timestamp};

const WRITES: [&str; 5] = ["proc_run", "proc_cancel", "proc_save", "proc_revert", "proc_delete"];

#[test]
fn the_catalog_marks_only_the_five_procedure_writes_as_writes() {
    let tools = catalog();
    assert_eq!(tools.len(), 13);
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
        parse(&t.name, &json!(args), MAX_ROWS).unwrap();
    }
    let mut names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    names.dedup();
    assert_eq!(names.len(), 13);
    // The two read tools of `fleetd/fleet-tools.md`, "Tools": a subsession
    // may call each.
    for name in ["alerts", "events"] {
        let tool = tools.iter().find(|t| t.name == name).unwrap();
        assert!(tool.read_only, "{name}");
    }
}

#[test]
fn the_catalog_describes_the_alerts_and_events_inputs() {
    let tools = catalog();
    let events = &tools.iter().find(|t| t.name == "events").unwrap().input_schema;
    assert_eq!(events["properties"]["kinds"]["type"], "array");
    assert_eq!(events["properties"]["kinds"]["items"]["type"], "string");
    assert_eq!(events["properties"]["after"]["type"], "integer");
    assert_eq!(events["properties"]["agent"]["type"], "string");
    assert_eq!(events["required"], json!([]));
    let alerts = &tools.iter().find(|t| t.name == "alerts").unwrap().input_schema;
    assert_eq!(alerts["properties"]["open"]["type"], "boolean");
    assert_eq!(alerts["properties"]["since"]["type"], "string");
    assert_eq!(alerts["properties"]["limit"]["type"], "integer");
    assert_eq!(alerts["required"], json!([]));
    assert_eq!(READABLE_KINDS.len(), 20);
    assert!(!READABLE_KINDS.contains(&"login_refused"));
}

#[test]
fn parse_gives_each_call_with_its_defaults() {
    assert_eq!(parse("status", &json!(null), MAX_ROWS), Ok(Call::Status { agent: None }));
    let pm = Call::Status { agent: Some("pm".into()) };
    assert_eq!(parse("status", &json!({"agent": "pm"}), MAX_ROWS), Ok(pm));
    assert_eq!(parse("proc_list", &json!({}), MAX_ROWS), Ok(Call::ProcList));
    let runs = Call::ProcRuns { name: Some("nightly".into()), status: None, limit: 20 };
    assert_eq!(parse("proc_runs", &json!({"name": "nightly"}), MAX_ROWS), Ok(runs));
    let run = Call::ProcRun { name: "nightly".into(), args: json!({}) };
    assert_eq!(parse("proc_run", &json!({"name": "nightly"}), MAX_ROWS), Ok(run));
    let day = json!({"day": "2026-12-04"});
    let run = Call::ProcRun { name: "nightly".into(), args: day.clone() };
    let args = json!({"name": "nightly", "args": day});
    assert_eq!(parse("proc_run", &args, MAX_ROWS), Ok(run));
    let save = Call::ProcSave { name: "n".into(), text: "t".into(), comment: String::new() };
    assert_eq!(parse("proc_save", &json!({"name": "n", "text": "t"}), MAX_ROWS), Ok(save));
    let back = Call::ProcRevert { name: "n".into(), version: 2, comment: "bad".into() };
    let args = json!({"name": "n", "version": 2, "comment": "bad"});
    assert_eq!(parse("proc_revert", &args, MAX_ROWS), Ok(back));
    let shown = Call::ProcShow { name: "n".into(), version: None };
    assert_eq!(parse("proc_show", &json!({"name": "n", "version": null}), MAX_ROWS), Ok(shown));
    let gone = Call::ProcDelete { name: "n".into() };
    assert_eq!(parse("proc_delete", &json!({"name": "n"}), MAX_ROWS), Ok(gone));
    assert_eq!(parse("proc_cancel", &json!({"run": 7}), MAX_ROWS), Ok(Call::ProcCancel { run: 7 }));
    let status = Call::ProcRunStatus { run: 7 };
    assert_eq!(parse("proc_run_status", &json!({"run": 7}), MAX_ROWS), Ok(status));
}

#[test]
fn parse_gives_the_alerts_and_events_with_their_defaults() {
    let open = Call::Alerts {
        open: true,
        since: Since::Back(Duration::from_hours(24)),
        agent: None,
        limit: 50,
    };
    assert_eq!(parse("alerts", &json!({}), MAX_ROWS), Ok(open.clone()));
    assert_eq!(parse("alerts", &json!(null), MAX_ROWS), Ok(open));
    let acked = Call::Alerts {
        open: false,
        since: Since::Back(Duration::from_hours(24 * 7)),
        agent: Some("pm".into()),
        limit: 5,
    };
    let args = json!({"open": false, "since": "7d", "agent": "pm", "limit": 5});
    assert_eq!(parse("alerts", &args, MAX_ROWS), Ok(acked));
    let when = "2026-11-24T08:00:00Z".parse::<jiff::Timestamp>().unwrap();
    let since = Since::At(Timestamp(when.as_millisecond()));
    let at = Call::Alerts { open: false, since, agent: None, limit: 50 };
    let args = json!({"open": false, "since": "2026-11-24T08:00:00Z"});
    assert_eq!(parse("alerts", &args, MAX_ROWS), Ok(at));
    let kinds = READABLE_KINDS.iter().map(|k| (*k).to_owned()).collect();
    let all = Call::Events { agent: None, after: 0, kinds, limit: 50 };
    assert_eq!(parse("events", &json!({}), MAX_ROWS), Ok(all));
    let some = Call::Events {
        agent: Some("pm".into()),
        after: 12,
        kinds: vec!["alert".into(), "alert_acked".into()],
        limit: 2,
    };
    let args = json!({"agent": "pm", "after": 12, "kinds": ["alert", "alert_acked"], "limit": 2});
    assert_eq!(parse("events", &args, MAX_ROWS), Ok(some));
    // `limit` is read against the cap fleetd gives the parse.
    let small = Call::Alerts {
        open: true,
        since: Since::Back(Duration::from_hours(24)),
        agent: None,
        limit: 5,
    };
    assert_eq!(parse("alerts", &json!({"limit": 5}), 5), Ok(small));
}

#[test]
fn a_bad_input_names_the_fix() {
    let err = |tool: &str, args: serde_json::Value| parse(tool, &args, MAX_ROWS).unwrap_err();
    assert_eq!(err("status", json!({"agnt": "pm"})), "fleet.status takes agent; got agnt");
    assert_eq!(err("proc_list", json!({"x": 1})), "fleet.proc_list takes no field; got x");
    assert_eq!(err("children", json!({})), "fleet.children needs agent: The agent's name.");
    let whole = "fleet.proc_cancel: run must be a whole number, 0 or more";
    assert_eq!(err("proc_cancel", json!({"run": "7"})), whole);
    assert_eq!(err("proc_cancel", json!({"run": -1})), whole);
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
    let none = "fleet has no tool ack. Tools: status, alerts, children, events, proc_list";
    assert!(err("ack", json!({})).starts_with(none));
}

#[test]
fn a_bad_alerts_or_events_input_names_the_fix() {
    let err = |tool: &str, args: serde_json::Value| parse(tool, &args, MAX_ROWS).unwrap_err();
    assert_eq!(
        err("alerts", json!({"agnet": "pm"})),
        "fleet.alerts takes open, since, agent, limit; got agnet"
    );
    assert_eq!(err("alerts", json!({"open": "yes"})), "fleet.alerts: open must be true or false");
    assert_eq!(
        err("alerts", json!({"since": "yesterday"})),
        "since yesterday is not RFC 3339 or a duration such as 24h"
    );
    let paging = "limit 201 is over 200. Page with after (fleet.events) or since (fleet.alerts)";
    assert_eq!(err("alerts", json!({"limit": 201})), paging);
    assert_eq!(err("events", json!({"limit": 201})), paging);
    assert_eq!(
        err("events", json!({"kinds": "alert"})),
        "fleet.events: kinds must be a list of strings"
    );
    assert_eq!(
        err("events", json!({"kinds": ["alert", "login_refused"]})),
        format!("kind login_refused is not readable. Kinds: {}", READABLE_KINDS.join(", "))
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

#[test]
fn render_shows_an_alert_ack_and_an_event_actor_as_dashboard_with_no_email() {
    let got = render(json!({
        "alerts": [{
            "seq": 9120,
            "raised_at": 1_793_628_000_000_i64,
            "agent": "pm",
            "code": "agent_down",
            "text": "pm is down",
            "delivery": "pushed",
            "acked": {"at": 1_793_628_060_000_i64, "by": "dashboard:op@example.com", "note": "yes"},
        }],
        "more": false,
        "events": [{
            "seq": 9121,
            "at": 1_793_628_060_000_i64,
            "kind": "alert_acked",
            "actor": "dashboard:op@example.com",
            "agent": "pm",
            "payload": {"alert_seq": 9120, "note": "yes"},
        }],
        "last_seq": 9121,
    }));
    let alert = &got["alerts"][0];
    assert_eq!(alert["raised_at"], "2026-11-02T14:00:00Z");
    assert_eq!(alert["delivery"], "pushed");
    assert_eq!(alert["acked"]["by"], "dashboard");
    assert_eq!(alert["acked"]["at"], "2026-11-02T14:01:00Z");
    assert_eq!(alert["acked"]["note"], "yes");
    let event = &got["events"][0];
    assert_eq!(event["at"], "2026-11-02T14:01:00Z");
    assert_eq!(event["actor"], "dashboard");
    assert_eq!(event["payload"], json!({"alert_seq": 9120, "note": "yes"}));
    assert_eq!(got["last_seq"], 9121);
    // An open alert has no ack, and a fleet alert no agent.
    let open = json!({"alerts": [{"seq": 1, "agent": null, "acked": null}], "more": true});
    assert_eq!(render(open.clone()), open);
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
    assert_eq!(counts, Counts { tools: 13, added: 13, gone: 0 });
    assert_eq!(catalog::url(db.db(), NAME).unwrap().as_deref(), Some(URL));
    let run = catalog::entry(db.db(), "fleet.proc_run").unwrap().unwrap();
    assert_eq!((run.url.as_str(), run.read_only, run.gone_at), (URL, false, None));
    assert!(catalog::entry(db.db(), "fleet.status").unwrap().unwrap().read_only);
    assert!(catalog::entry(db.db(), "fleet.alerts").unwrap().unwrap().read_only);
    assert!(catalog::entry(db.db(), "fleet.events").unwrap().unwrap().read_only);
    let again = ensure(&mut db).unwrap();
    assert_eq!(again, Counts { tools: 13, added: 0, gone: 0 });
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
    assert_eq!(counts, Counts { tools: 13, added: 13, gone: 1 });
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
