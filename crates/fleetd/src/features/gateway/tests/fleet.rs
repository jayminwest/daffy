//! The built-in backend `fleet` through the gateway
//! (`fleetd/fleet-tools.md`, "Tests"; `fleetd/procedures.md`, "Agent
//! tools"): its row and catalog, the gateway's checks on its calls, and
//! each tool's answer.

use daffy_core::Clock;
use daffy_core::children::ChildContext;
use daffy_core::codemode::CallOutcome;
<<<<<<< HEAD
use daffy_core::log::payloads::{ModelId, SubsessionStarted};
=======
use daffy_core::fleet::auth::LoginRefused;
>>>>>>> a40a9b9 (feat(fleetd): add fleet.alerts and fleet.events built-in tools (daffy-42b09b))
use daffy_core::procedure::journal::{Call, CallKind};

use super::children::Child;
use super::*;
use crate::tests::run_fixture::{self, FLEET_VM, VM, from_run};

/// [`world`] with procedures on.
async fn proc_world() -> World {
    world(|s| (s.proc.enable, s.proc.fleet_vm) = (true, FLEET_VM.into())).await
}

fn text(name: &str, extra: &str, body: &str) -> String {
    format!(
        "export const meta = {{ name: \"{name}\", {extra} }};\n\
         export default async function (input) {{ return {body}; }}\n"
    )
}

impl World {
    async fn op(&self, request: Value) -> Value {
        ask(self.fleetd.socket(), &[&request.to_string()]).await.remove(0)
    }

    /// Call `n` of `fleet.<tool>`: its `ok` value.
    async fn ok(&mut self, n: u32, tool: &str, args: Value) -> Value {
        let got = answer(&self.call(n, &format!("fleet.{tool}"), args).await);
        assert_eq!(got.outcome, CallOutcome::Ok, "{tool}: {}", got.value);
        got.value
    }

    /// Call `n` of `fleet.<tool>`: the text of its `tool_error`.
    async fn error(&mut self, n: u32, tool: &str, args: Value) -> String {
        let got = answer(&self.call(n, &format!("fleet.{tool}"), args).await);
        assert_eq!(got.outcome, CallOutcome::ToolError, "{tool}: {}", got.value);
        got.value.as_str().unwrap().to_owned()
    }

    fn count(&self, table: &str) -> i64 {
        let db = self.fleetd.fleet().reader().unwrap();
        db.db().query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_fleet_has_the_backend_with_its_catalog_and_it_cannot_be_removed_or_added() {
    let w = world(|_| {}).await;
    let all = w.op(json!({"op": "tools_backends"})).await;
    let fleet = &all["backends"][0];
    assert_eq!((&fleet["name"], &fleet["url"]), (&json!("fleet"), &json!("fleetd:builtin")));
    assert_eq!(fleet["tools"], 13, "{fleet}");
    let rm = w.op(json!({"op": "tools_backend_rm", "name": "fleet"})).await;
    assert_eq!(rm["code"], "conflict", "{rm}");
    assert_eq!(rm["error"], "fleet is built in: it cannot be removed");
    assert_eq!(rm["hint"], "revoke its grants instead: daffy tools revoke <agent> 'fleet.*'");
    for op in ["tools_backend_add", "tools_backend_set"] {
        let v = w.op(json!({"op": op, "name": "fleet", "url": URL, "auth": "integration"})).await;
        assert_eq!(v["code"], "conflict", "{op}: {v}");
        assert_eq!(v["error"], "fleet is fleetd's built-in backend", "{op}");
    }
    let refreshed = w.op(json!({"op": "tools_refresh", "backend": "fleet"})).await;
    let one = &refreshed["backends"][0];
    assert_eq!(
        (&one["tools"], &one["added"], &one["error"]),
        (&json!(13), &json!(0), &Value::Null)
    );
    assert_eq!(w.fake.calls().len(), 0, "no MCP server is asked");
    let text = w.search("proc_list").await;
    assert!(text.starts_with("fleet.proc_list: not granted."), "{text}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_needs_a_grant_and_leaves_one_call_row_and_no_event() {
    let mut w = world(|_| {}).await;
    w.clock.set(AT_1400);
    let no = answer(&w.call(1, "fleet.status", json!({})).await);
    assert_eq!(no.outcome, CallOutcome::NotGranted);
    w.grant("fleet.*");
    let (calls, events) = (w.count("gateway_calls"), w.count("fleet_events"));
    let all = w.ok(2, "status", json!({})).await;
    assert_eq!(all["kill_switch"], false, "{all}");
    assert_eq!(all["at"], "2026-11-02T14:00:00Z", "{all}");
    assert_eq!(all["agents"][0]["agent"], "pm", "{all}");
    assert!(all["agents"][0].get("open_alerts").is_some(), "{all}");
    assert_eq!(w.count("gateway_calls"), calls + 1);
    assert_eq!(w.count("fleet_events"), events, "a read writes no fleet event");
    // A done key answers its record: the later state does not show.
    w.fleetd.fleet().write(|db| supervision::kill(db, &Actor::Operator, "stop")).unwrap();
    let again = answer(&w.send("pm", 2, "fleet.status", &json!({})).await);
    assert_eq!(again.value, all);
    assert_eq!(refused(&w.call(3, "fleet.status", json!({})).await), "kill_switch");
    assert_eq!(w.fake.calls().len(), 0, "no backend is called");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_input_or_an_unknown_name_is_a_tool_error_that_says_what_to_do() {
    let mut w = world(|_| {}).await;
    w.grant("fleet.*");
    let one = w.ok(1, "status", json!({"agent": "pm"})).await;
    assert_eq!(one["agent"], "pm", "{one}");
    assert_eq!(
        w.error(2, "status", json!({"agnt": "pm"})).await,
        "fleet.status takes agent; got agnt"
    );
    assert_eq!(w.error(3, "status", json!({"agent": "qa"})).await, "no agent qa. Agents: pm");
    assert_eq!(
        w.error(4, "status", json!({"agent": "pm/lead"})).await,
        "pm has no child pm/lead. Call fleet.children {\"agent\":\"pm\"}"
    );
    assert_eq!(w.ok(5, "children", json!({"agent": "pm"})).await["children"], json!([]));
    let e = w.error(6, "children", json!({})).await;
    assert!(e.starts_with("fleet.children needs agent"), "{e}");
    let e = w.error(7, "proc_show", json!({"name": "nope"})).await;
    assert!(e.starts_with("no procedure nope"), "{e}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subsession_reads_the_fleet_and_its_write_is_refused() {
    let w = world(|_| {}).await;
    w.grant("fleet.*");
    let mut sub = Child::new(&w, "pm/sub-12");
    assert_eq!(sub.call(&w, 1, "fleet.proc_list").await, CallOutcome::Ok);
    assert_eq!(sub.call(&w, 2, "fleet.proc_save").await, CallOutcome::Writes);
    assert_eq!(sub.call(&w, 3, "fleet.proc_run").await, CallOutcome::Writes);
    // The two read tools of `fleetd/fleet-tools.md`: a subsession may call
    // each (check 8, A19).
    assert_eq!(sub.call(&w, 4, "fleet.alerts").await, CallOutcome::Ok);
    assert_eq!(sub.call(&w, 5, "fleet.events").await, CallOutcome::Ok);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_saves_shows_reverts_and_deletes_a_procedure_as_itself() {
    let mut w = proc_world().await;
    w.grant("fleet.*");
    let v1 = text("digest", "", "1");
    let saved = w.ok(1, "proc_save", json!({"name": "digest", "text": v1})).await;
    assert_eq!((&saved["version"], &saved["added"]), (&json!(1), &json!(true)), "{saved}");
    assert_eq!(saved["saved_by"], "agent:pm", "{saved}");
    let same = w.ok(2, "proc_save", json!({"name": "digest", "text": v1})).await;
    assert_eq!((&same["version"], &same["added"]), (&json!(1), &json!(false)), "{same}");
    let v2 = text("digest", "", "2");
    let args = json!({"name": "digest", "text": v2, "comment": "two"});
    assert_eq!(w.ok(3, "proc_save", args).await["version"], 2);
    let bad = w.error(4, "proc_save", json!({"name": "digest", "text": "let x = 1;"})).await;
    assert!(bad.contains("meta"), "{bad}");
    let shown = w.ok(5, "proc_show", json!({"name": "digest"})).await;
    assert_eq!((&shown["version"], &shown["text"]), (&json!(2), &json!(v2)), "{shown}");
    assert_eq!(shown["comment"], "two");
    let back = w.ok(6, "proc_revert", json!({"name": "digest", "version": 1})).await;
    assert_eq!(back["version"], 3, "{back}");
    let old = w.ok(7, "proc_show", json!({"name": "digest", "version": 3})).await;
    assert_eq!(old["text"], json!(v1));
    let list = w.ok(8, "proc_list", json!({})).await;
    assert_eq!(list["procedures"][0]["name"], "digest", "{list}");
    assert_eq!(
        w.ok(9, "proc_delete", json!({"name": "digest"})).await,
        json!({"procedure": "digest"})
    );
    assert_eq!(w.ok(10, "proc_list", json!({})).await["procedures"], json!([]));
    // A save of a deleted name brings it back.
    let again = w.ok(11, "proc_save", json!({"name": "digest", "text": v2})).await;
    assert_eq!(again["added"], true, "{again}");
    let db = w.fleetd.fleet().reader().unwrap();
    let by: Vec<String> = db
        .db()
        .prepare("SELECT DISTINCT actor FROM fleet_events WHERE kind LIKE 'procedure_%'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(by, ["agent:pm"]);
    drop(db);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_runs_a_procedure_that_lists_it_and_cancels_only_its_own_run() {
    let mut w = proc_world().await;
    w.grant("fleet.*");
    run_fixture::run(w.fleetd.fleet());
    let e = w.error(1, "proc_run", json!({"name": "nightly"})).await;
    assert!(e.starts_with("pm is not in trigger.agents of procedure nightly. "), "{e}");
    let e = w.error(2, "proc_cancel", json!({"run": 1})).await;
    assert!(e.starts_with("run 1 was started by operator, not by pm. "), "{e}");
    let mine = text("mine", "trigger: { agents: [\"pm\"] }", "1");
    w.ok(3, "proc_save", json!({"name": "mine", "text": mine})).await;
    let run = w.ok(4, "proc_run", json!({"name": "mine", "args": {"pr": 7}})).await["run"].clone();
    assert_eq!(run, 2);
    let one = w.ok(5, "proc_run_status", json!({"run": run})).await;
    let row = &one["run"];
    assert_eq!((&row["procedure"], &row["trigger"]), (&json!("mine"), &json!("agent")), "{one}");
    assert_eq!(row["actor"], "agent:pm", "{one}");
    assert!(row.get("input").is_none(), "{one}");
    let input: String = {
        let db = w.fleetd.fleet().reader().unwrap();
        db.db().query_row("SELECT input FROM runs WHERE id = 2", [], |r| r.get(0)).unwrap()
    };
    let input: Value = serde_json::from_str(&input).unwrap();
    assert_eq!((&input["trigger"]["agent"], &input["args"]), (&json!("pm"), &json!({"pr": 7})));
    let runs = w.ok(6, "proc_runs", json!({"name": "mine"})).await;
    assert_eq!(runs["runs"].as_array().unwrap().len(), 1, "{runs}");
    assert!(runs["runs"][0].get("result").is_none(), "{runs}");
    let done = w.ok(7, "proc_cancel", json!({"run": run})).await;
    assert_eq!(done, json!({"run": 2, "changed": true}));
    let row = w.ok(8, "proc_run_status", json!({"run": run})).await["run"].clone();
    assert_eq!(row["status"], "cancelled", "{row}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_s_script_reads_through_execute_and_never_edits_a_procedure() {
    let w = proc_world().await;
    run_fixture::run(w.fleetd.fleet());
    let p = Pattern::parse("fleet.*").unwrap();
    w.fleetd
        .fleet()
        .write(|db| db.transaction(|tx| grants::grant(tx, "proc:nightly", &p, &Actor::Operator)))
        .unwrap();
    let execute = async |n: u32, tool: &str, args: Value| {
        let call = Call::new(n, CallKind::Execute, tool, args.clone());
        run_fixture::report(w.fleetd.fleet(), &call);
        let req = reqwest::Client::new()
            .post(format!("{}/v1/tools/call", w.addr()))
            .header("x-daffy-step", 0)
            .header("x-daffy-call", n)
            .header("content-type", "application/json")
            .body(json!({"tool": tool, "args": args}).to_string());
        let res = from_run(req, VM, "run-1").send().await.unwrap();
        let status = res.status().as_u16();
        answer(&(status, serde_json::from_slice(&res.bytes().await.unwrap()).unwrap()))
    };
    let list = execute(1, "fleet.proc_list", json!({})).await;
    assert_eq!(list.outcome, CallOutcome::Ok, "{}", list.value);
    assert_eq!(list.value["procedures"][0]["name"], "nightly");
    let rm = execute(2, "fleet.proc_delete", json!({"name": "nightly"})).await;
    assert_eq!(rm.outcome, CallOutcome::ToolError);
    let e = rm.value.as_str().unwrap();
    assert!(e.starts_with("fleet.proc_delete is for agents; run 1 is a procedure's script"), "{e}");
    // A run starts a run one deeper, with no trigger.agents entry.
    let run = execute(3, "fleet.proc_run", json!({"name": "nightly"})).await;
    assert_eq!(run.value, json!({"run": 2}), "{:?}", run.outcome);
    let db = w.fleetd.fleet().reader().unwrap();
    let (depth, actor): (u32, String) = db
        .db()
        .query_row("SELECT depth, actor FROM runs WHERE id = 2", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!((depth, actor.as_str()), (1, "fleetd"));
    drop(db);
    w.fleetd.stop().await;
}

<<<<<<< HEAD
/// A call of `agent` that `upstream` served, at `at`.
fn served(w: &World, agent: &str, upstream: &str, at: i64) {
    w.fleetd
        .fleet()
        .write(|db| {
            db.db().execute(
                "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash,
                                          bytes, upstream)
                 VALUES (?1, 1, ?3, 'm', 'h', 1, ?2)",
                rusqlite::params![agent, upstream, at],
            )?;
            Ok(())
        })
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_fleet_tools_name_the_upstream_that_served_the_latest_call() {
    let mut w = world(|_| {}).await;
    w.grant("fleet.*");
    w.clock.set(AT_1400);
    let now = w.clock.now().as_millis();
    served(&w, "pm", "Anthropic", now - 1_000);
    let one = w.ok(1, "status", json!({"agent": "pm"})).await;
    assert_eq!(one["upstream"], "Anthropic", "{one}");
    let all = w.ok(2, "status", json!({})).await;
    assert_eq!(all["agents"][0]["upstream"], "Anthropic", "{all}");
    // A child of `pm`, with its own call.
    let started = SubsessionStarted {
        step_id: Seq(12),
        context: ChildContext::Fresh,
        model: ModelId("m".into()),
        tools: Vec::new(),
        worktree: None,
        unit: "daffy-sub-12".into(),
    };
    w.log.append(NewEvent::new(EventKind::SubsessionStarted(started))).unwrap();
    w.push().await;
    served(&w, "pm/sub-12", "Bedrock", now - 500);
    let kids = w.ok(3, "children", json!({"agent": "pm"})).await;
    assert_eq!(kids["children"][0]["path"], "pm/sub-12", "{kids}");
    assert_eq!(kids["children"][0]["upstream"], "Bedrock", "{kids}");
    let child = w.ok(4, "status", json!({"agent": "pm/sub-12"})).await;
    assert_eq!(child["upstream"], "Bedrock", "{child}");
    w.fleetd.stop().await;
}

/// Raises `code` about `agent` (or the fleet), as fleetd's own sources do.
fn raise(w: &World, agent: Option<&str>, code: &str, text: &str) -> Seq {
    w.fleetd.fleet().write(|db| supervision::alerts::raise(db, agent, code, text)).unwrap()
}

/// Acks `seq` as `by`, as the dashboard's Alerts page does.
fn ack(w: &World, seq: Seq, by: &Actor) {
    let done = w.fleetd.fleet().write(|db| Ok(supervision::acks::ack(db, &[seq], by, "seen")));
    assert_eq!(done.unwrap().unwrap(), [seq]);
}

/// Checks an open `agent_down` alert returned by `fleet.alerts`.
fn assert_open_alert(open: &Value, seq: Seq) {
    let alert = &open["alerts"][0];
    assert_eq!(
        (&alert["seq"], &alert["code"], &alert["agent"], &alert["raised_at"]),
        (&json!(seq.get()), &json!("agent_down"), &json!("pm"), &json!("2026-11-02T14:00:00Z")),
        "{open}"
    );
    assert_eq!(
        (&alert["text"], &alert["acked"], &open["more"]),
        (&json!("pm is down: unit inactive"), &Value::Null, &json!(false)),
        "{open}"
    );
}

/// Acks `seq` as a dashboard operator and checks `fleet.alerts` omits email.
async fn assert_acked_alert(w: &World, seq: Seq) {
    ack(w, seq, &Actor::Dashboard("op@example.com".into()));
    assert_eq!(w.ok(4, "alerts", json!({})).await["alerts"], json!([]));
    let acked = w.ok(5, "alerts", json!({"open": false, "since": "7d"})).await;
    let alert = &acked["alerts"][0];
    assert_eq!(
        (&alert["acked"]["by"], &alert["acked"]["note"], &alert["acked"]["at"], &acked["more"]),
        (&json!("dashboard"), &json!("seen"), &json!("2026-11-02T14:00:00Z"), &json!(false)),
        "{acked}"
    );
}

/// `fleet.alerts` (`fleetd/fleet-tools.md`, "Tests"): no grant, an open
/// alert, an acked one, and the dashboard's ack with no email.
#[tokio::test(flavor = "multi_thread")]
async fn fleet_alerts_reads_open_and_acked_alerts_with_no_email() {
    let mut w = world(|_| {}).await;
    w.clock.set(AT_1400);
    let no = answer(&w.call(1, "fleet.alerts", json!({})).await);
    assert_eq!(no.outcome, CallOutcome::NotGranted);
    let text = w.search("alerts").await;
    let hint = "fleet.alerts: not granted. Ask the operator to grant it: daffy tools grant pm \
                fleet.alerts";
    assert!(text.contains(hint), "{text}");
    w.grant("fleet.*");
    let seq = raise(&w, Some("pm"), "agent_down", "pm is down: unit inactive");
    let (calls, events) = (w.count("gateway_calls"), w.count("fleet_events"));
    let open = w.ok(2, "alerts", json!({})).await;
    assert_open_alert(&open, seq);
    assert_eq!((w.count("gateway_calls"), w.count("fleet_events")), (calls + 1, events));
    let status = w.ok(3, "status", json!({"agent": "pm"})).await;
    let codes = status["open_alerts"].as_array().unwrap();
    assert!(codes.iter().any(|c| c.as_str() == Some("agent_down")), "{status}");
    assert_acked_alert(&w, seq).await;
    w.fleetd.stop().await;
}

/// `fleet.events` (`fleetd/fleet-tools.md`, "Tests"): readable kinds,
/// dashboard actor without email, a kind outside the list, and no
/// `login_refused` row.
#[tokio::test(flavor = "multi_thread")]
async fn fleet_events_reads_readable_kinds_with_no_email() {
    let mut w = world(|_| {}).await;
    w.clock.set(AT_1400);
    w.grant("fleet.*");
    let seq = raise(&w, Some("pm"), "agent_down", "pm is down: unit inactive");
    ack(&w, seq, &Actor::Dashboard("op@example.com".into()));
    // A `login_refused` row stays out of every answer.
    let refused = LoginRefused { user: "usr-x".into(), code: "no_login".into(), path: "/".into() };
    w.fleetd.fleet().write(|db| db.append(&Actor::Operator, None, &refused)).unwrap();
    let events = w.ok(1, "events", json!({})).await;
    let rows = events["events"].as_array().unwrap();
    let kinds: Vec<&str> = rows.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"alert") && kinds.contains(&"alert_acked"), "{events}");
    assert!(!kinds.contains(&"login_refused"), "{events}");
    let row = rows.iter().find(|e| e["kind"] == "alert_acked").unwrap();
    assert_eq!(
        (&row["actor"], &row["agent"], &row["at"], &row["payload"]),
        (
            &json!("dashboard"),
            &json!("pm"),
            &json!("2026-11-02T14:00:00Z"),
            &json!({"alert_seq": seq.get(), "note": "seen"}),
        ),
        "{events}"
    );
    let last = events["last_seq"].as_u64().unwrap();
    assert!(last > seq.get(), "{events}");
    let e = w.error(2, "events", json!({"kinds": ["login_refused"]})).await;
    let prefix = "kind login_refused is not readable. Kinds: fleetd_started, kill_switch_set";
    assert!(e.starts_with(prefix), "{e}");
    w.fleetd.stop().await;
}

/// `fleet_tools.max_rows` (`fleetd/fleet-tools.md`, "Config"): a `limit`
/// over it is a `tool_error` that names the paging field of each tool.
#[tokio::test(flavor = "multi_thread")]
async fn a_limit_over_the_configured_max_rows_is_a_tool_error() {
    let mut w = world(|s| s.fleet_tools_max_rows = 5).await;
    w.grant("fleet.*");
    let paging = "limit 6 is over 5. Page with after (fleet.events) or since (fleet.alerts)";
    assert_eq!(w.error(1, "alerts", json!({"limit": 6})).await, paging);
    assert_eq!(w.error(2, "events", json!({"limit": 6})).await, paging);
    assert_eq!(w.ok(3, "alerts", json!({"limit": 5})).await["more"], false);
    let five = w.ok(4, "events", json!({"limit": 5})).await;
    assert!(five["events"].as_array().unwrap().len() <= 5, "{five}");
    w.fleetd.stop().await;
}
