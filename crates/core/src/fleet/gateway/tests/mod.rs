//! The gateway's checks, record, catalog and grants on a real `fleet.db`
//! and replica, no HTTP (`fleetd/gateway.md`, "Tests").

mod admin;
mod attribution;
mod runs;

use std::sync::Arc;

use serde_json::{Value, json};
use tempfile::TempDir;

use super::catalog::{self, Counts, Tool};
use super::*;
use crate::codemode::gateway::{Answer, Call, Search};
use crate::codemode::grants::Pattern;
use crate::codemode::{CallOutcome, args_hash};
use crate::fleet::{Actor, BASE, FleetDb, FleetEvent};
use crate::log::payloads::{
    EffectPolicy, GatewayCallStarted, Outcome, StepCompleted, StepKind, StepOutput, StepStarted,
    ToolCall,
};
use crate::log::{EventKind, NewEvent, StepLink, Store};
use crate::proxy::{Code, Stop};
use crate::replica::{After, Replica, batch};
use crate::{Clock, FakeClock, Seq};

const DASH: &str = "op@example.com";

struct Fx {
    _dir: TempDir,
    clock: Arc<FakeClock>,
    agent: Store,
    replica: Replica,
    fleet: FleetDb,
}

fn tool(name: &str, description: &str, props: &[&str]) -> Tool {
    let properties: serde_json::Map<String, Value> =
        props.iter().map(|p| ((*p).to_owned(), json!({"type": "string"}))).collect();
    Tool {
        name: name.into(),
        description: description.into(),
        input_schema: json!({"type": "object", "properties": properties}),
        read_only: false,
    }
}

/// GitHub's tools; `get_me` is read-only.
fn github() -> Vec<Tool> {
    vec![
        tool("create_issue", "Create a new issue in a GitHub repository.", &["owner", "title"]),
        Tool { read_only: true, ..tool("get_me", "Get the authenticated user.", &[]) },
        tool("delete_repository", "Delete a repository.", &["owner", "repo"]),
    ]
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let agent = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
    let replica = Replica::create(&dir.path().join("pm.db"), 1, clock.clone()).unwrap();
    let mut fleet = FleetDb::open(&dir.path().join("fleet.db"), clock.clone()).unwrap();
    fleet.migrate(&[BASE, crate::fleet::definitions::SCHEMA, SCHEMA]).unwrap();
    let mut fx = Fx { _dir: dir, clock, agent, replica, fleet };
    let url = "https://github-mcp.int.exe.xyz/mcp/";
    fx.fleet.transaction(|tx| catalog::add_backend(tx, "github", url, &Actor::Operator)).unwrap();
    fx.refresh(&github());
    fx
}

fn call(tool: &str, args: Value) -> Call {
    Call { tool: tool.into(), args }
}

impl Fx {
    fn refresh(&mut self, tools: &[Tool]) -> Counts {
        self.fleet
            .transaction(|tx| catalog::refreshed(tx, "github", tools, &Actor::Fleetd))
            .unwrap()
    }

    fn grant(&mut self, pattern: &str) -> bool {
        let p = Pattern::parse(pattern).unwrap();
        let by = Actor::Dashboard(DASH.into());
        self.fleet.transaction(|tx| grants::grant(tx, "pm", &p, &by)).unwrap()
    }

    fn revoke(&mut self, pattern: &str, reason: &str) -> bool {
        let p = Pattern::parse(pattern).unwrap();
        self.fleet.transaction(|tx| grants::revoke(tx, "pm", &p, &Actor::Operator, reason)).unwrap()
    }

    fn claim(&mut self, n: u32, c: &Call) -> Claimed {
        let key = format!("pm/3/5/{n}");
        let one = Claim { key: &key, agent: "pm", step_id: Seq(5), n, call: c, run: None };
        self.fleet.transaction(|tx| claim(tx, &one)).unwrap()
    }

    fn finish(&mut self, n: u32, c: &Call, reply: Reply, max: u64) -> Answer {
        let key = format!("pm/3/5/{n}");
        let one = Claim { key: &key, agent: "pm", step_id: Seq(5), n, call: c, run: None };
        let to = Target {
            backend: "github".into(),
            url: String::new(),
            auth: backends::Auth::Integration,
            name: String::new(),
        };
        finish(self.fleet.db(), &one, &to, reply, 7, max).unwrap()
    }

    fn sql(&self, sql: &str) {
        self.fleet.db().execute_batch(sql).unwrap();
    }

    fn search(&self, q: &str) -> String {
        let s = Search { q: q.into(), limit: None };
        catalog::search(self.fleet.db(), "pm", None, &s).unwrap().text
    }

    fn events(&self) -> Vec<FleetEvent> {
        self.fleet.events(Seq(0), 1000).unwrap()
    }

    /// A `codemode` step's `step_started`.
    fn step(&mut self, name: &str) -> Seq {
        let s = StepStarted {
            kind: StepKind::Tool {
                name: name.into(),
                call: ToolCall { model_step: Seq(1), tool_use_id: "tu".into() },
            },
            input: json!({"script": "await execute(..)"}),
            policy: EffectPolicy::Rerun,
            attempt: 1,
        };
        self.agent.append(NewEvent::new(EventKind::StepStarted(s)).step(StepLink::This)).unwrap()
    }

    fn started(&mut self, step: Seq, n: u32, c: &Call) {
        let s = GatewayCallStarted {
            step_id: step,
            attempt: 1,
            n,
            tool: c.tool.clone(),
            args: c.args.clone(),
            args_hash: args_hash(&c.args),
            runtime: "quickjs-A".into(),
        };
        let e = NewEvent::new(EventKind::GatewayCallStarted(s)).step(StepLink::Of(step));
        self.agent.append(e).unwrap();
    }

    fn completed(&mut self, step: Seq) {
        let c = StepCompleted {
            outcome: Outcome::Ok,
            output: StepOutput::Failed { error: "done".into() },
            duration_ms: 1,
            verified: false,
        };
        let e = NewEvent::new(EventKind::StepCompleted(c)).step(StepLink::Of(step));
        self.agent.append(e).unwrap();
    }

    fn sync(&mut self) {
        let mut after = After::start();
        loop {
            let push = batch(&self.agent, &after, 1 << 20).unwrap();
            let done = push.events.is_empty();
            let ok = self.replica.accept("pm", &push).unwrap();
            after = After { seq: ok.replicated_seq, hash: ok.last_hash };
            if done {
                return;
            }
        }
    }

    fn logged(&mut self, step: Seq, n: u32, c: &Call) -> Result<Logged, Stop> {
        logged(self.replica.store().db(), "pm", step, n, c)
    }
}

fn answered(c: Claimed) -> Answer {
    match c {
        Claimed::Answered(a) => a,
        other => panic!("not answered: {other:?}"),
    }
}

fn refused(c: Claimed) -> Code {
    match c {
        Claimed::Refused(r) => r.code,
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn a_refresh_upserts_marks_gone_and_brings_back() {
    let mut fx = fx();
    let e = catalog::entry(fx.fleet.db(), "github.get_me").unwrap().unwrap();
    assert_eq!((e.backend.as_str(), e.name.as_str(), e.gone_at), ("github", "get_me", None));
    assert_eq!(e.url, "https://github-mcp.int.exe.xyz/mcp/");
    fx.clock.advance(std::time::Duration::from_secs(1));
    let less = fx.refresh(&github()[..2]);
    assert_eq!(less, Counts { tools: 2, added: 0, gone: 1 });
    let gone = catalog::entry(fx.fleet.db(), "github.delete_repository").unwrap().unwrap();
    assert_eq!(gone.gone_at, Some(fx.clock.now()));
    let again = fx.refresh(&github());
    assert_eq!(again, Counts { tools: 3, added: 1, gone: 0 });
    assert_eq!(
        catalog::entry(fx.fleet.db(), "github.delete_repository").unwrap().unwrap().gone_at,
        None
    );
    let kinds: Vec<_> = fx.events().into_iter().map(|e| (e.kind, e.actor)).collect();
    assert_eq!(kinds[0], ("tool_backend_added".into(), "operator".into()));
    assert_eq!(kinds[1], ("tool_catalog_refreshed".into(), "fleetd".into()));
    assert_eq!(catalog::backends(fx.fleet.db()).unwrap(), ["github"]);
    catalog::refresh_failed(fx.fleet.db(), "github", "connect refused").unwrap();
    let err: Option<String> =
        fx.fleet.db().query_row("SELECT error FROM tool_backends", [], |r| r.get(0)).unwrap();
    assert_eq!(err.as_deref(), Some("connect refused"));
    let missing = fx.fleet.transaction(|tx| catalog::refreshed(tx, "gitlab", &[], &Actor::Fleetd));
    assert!(missing.is_err());
}

#[test]
fn search_ranks_by_bm25_shows_status_and_skips_gone_tools() {
    let mut fx = fx();
    fx.grant("github.create_issue");
    let text = fx.search("issue");
    assert!(text.starts_with("github.create_issue: granted\n  Create a new issue"), "{text}");
    assert!(text.contains("  input: {\"properties\""), "{text}");
    // Property names are indexed; a query word that matches nothing is no error.
    let repo = fx.search("repo \"quoted*");
    assert!(
        repo.starts_with(
            "github.delete_repository: not granted. Ask the operator to grant it: daffy tools grant pm github.delete_repository"
        ),
        "{repo}"
    );
    fx.refresh(&github()[..2]);
    assert_eq!(fx.search("repo"), "no tools match \"repo\". Backends: github.");
    // No word: the catalog by name.
    let all = fx.search("  ");
    let names: Vec<_> = all.lines().filter(|l| !l.starts_with(' ')).collect();
    assert_eq!(names[0], "github.create_issue: granted");
    assert!(names[1].starts_with("github.get_me: not granted"));
    assert_eq!(names.len(), 2);
}

#[test]
fn grants_and_revokes_follow_the_most_specific_row() {
    let mut fx = fx();
    assert!(!fx.revoke("github.*", "nothing to revoke"));
    assert!(fx.grant("github.*"));
    assert!(!fx.grant("github.*"));
    assert!(fx.revoke("github.delete_repository", "too broad"));
    assert!(!fx.revoke("github.delete_repository", "again"));
    let rows = grants::rows(fx.fleet.db(), "pm").unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].pattern.as_str(), "github.*");
    assert_eq!(rows[1].granted, None);
}

#[test]
fn a_grant_after_a_revoke_holds_for_new_keys_only() {
    let mut fx = fx();
    fx.grant("github.*");
    fx.revoke("github.delete_repository", "too broad");
    assert!(matches!(fx.claim(1, &call("github.get_me", json!({}))), Claimed::Send(_)));
    let delete = call("github.delete_repository", json!({"repo": "x"}));
    let revoked = answered(fx.claim(2, &delete));
    assert_eq!(revoked.outcome, CallOutcome::Revoked);
    assert_eq!(
        revoked.value,
        json!(
            "tool github.delete_repository was revoked at 2026-01-01T00:00:00Z by operator: too broad"
        )
    );
    // A grant again clears the revoke; a later key sees it, the stored one does not.
    assert!(fx.grant("github.delete_repository"));
    assert!(matches!(fx.claim(3, &delete), Claimed::Send(_)));
    assert_eq!(answered(fx.claim(2, &delete)), revoked);
    let kinds: Vec<_> = fx
        .events()
        .into_iter()
        .filter(|e| e.kind.starts_with("tool_") && e.agent.is_some())
        .map(|e| (e.kind, e.actor))
        .collect();
    let dash = format!("dashboard:{DASH}");
    assert_eq!(
        kinds,
        [
            ("tool_granted".into(), dash.clone()),
            ("tool_revoked".into(), "operator".into()),
            ("tool_granted".into(), dash),
        ]
    );
}

#[test]
fn checks_six_and_seven_store_their_answer_done() {
    let mut fx = fx();
    let unknown = answered(fx.claim(1, &call("github.nope", json!({}))));
    assert_eq!(
        unknown,
        Answer {
            outcome: CallOutcome::UnknownTool,
            value: json!("tool github.nope does not exist. Use search_tools.")
        }
    );
    let not = answered(fx.claim(2, &call("github.get_me", json!({}))));
    assert_eq!(not.outcome, CallOutcome::NotGranted);
    assert!(not.value.as_str().unwrap().ends_with("daffy tools grant pm github.get_me"));
    fx.refresh(&github()[..2]);
    let gone = answered(fx.claim(3, &call("github.delete_repository", json!({}))));
    assert_eq!(gone.outcome, CallOutcome::Gone);
    // Stored: a later grant does not change the answer of key 2.
    fx.grant("github.*");
    assert_eq!(answered(fx.claim(2, &call("github.get_me", json!({})))), not);
    let state: String = fx
        .fleet
        .db()
        .query_row("SELECT state FROM gateway_calls WHERE key = 'pm/3/5/2'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(state, "done");
}

#[test]
fn a_sent_key_is_in_flight_until_finished_then_answers_its_record() {
    let mut fx = fx();
    fx.grant("github.*");
    let c = call("github.create_issue", json!({"title": "t", "owner": "o"}));
    let Claimed::Send(to) = fx.claim(1, &c) else { panic!("not sent") };
    assert_eq!((to.backend.as_str(), to.name.as_str()), ("github", "create_issue"));
    assert_eq!(fx.claim(1, &c), Claimed::InFlight);
    assert_eq!(answer_of(fx.fleet.db(), "pm/3/5/1").unwrap(), None);
    // Another args_hash for the key.
    let other = call("github.create_issue", json!({"title": "u"}));
    assert_eq!(refused(fx.claim(1, &other)), Code::NotLogged);
    let ok = fx.finish(1, &c, Reply::Ok(json!({"number": 7})), 1000);
    assert_eq!(ok, Answer::ok(json!({"number": 7})));
    // The answer never changes once stored.
    assert_eq!(fx.finish(1, &c, Reply::Unknown, 1000), ok);
    // The kill switch refuses a new key; a done key still answers.
    fx.sql("UPDATE fleet_state SET kill_switch = 1");
    assert_eq!(answered(fx.claim(1, &c)), ok);
    assert_eq!(refused(fx.claim(2, &c)), Code::KillSwitch);
    fx.sql("UPDATE fleet_state SET kill_switch = 0; INSERT INTO holds VALUES ('pm', 0, 'look')");
    assert_eq!(refused(fx.claim(2, &c)), Code::AgentStopped);
    let rows: i64 =
        fx.fleet.db().query_row("SELECT COUNT(*) FROM gateway_calls", [], |r| r.get(0)).unwrap();
    assert_eq!(rows, 1);
}

#[test]
fn each_reply_maps_to_its_outcome_and_long_results_are_cut() {
    let mut fx = fx();
    fx.grant("github.*");
    let c = |n: u32| call("github.get_me", json!({ "n": n }));
    let send = |fx: &mut Fx, n: u32, reply: Reply, max: u64| {
        assert!(matches!(fx.claim(n, &c(n)), Claimed::Send(_)));
        fx.finish(n, &c(n), reply, max)
    };
    let err = send(&mut fx, 1, Reply::ToolError("404 not found".into()), 100);
    assert_eq!(err, Answer { outcome: CallOutcome::ToolError, value: json!("404 not found") });
    let down = send(&mut fx, 2, Reply::NotSent("connection refused".into()), 100);
    assert_eq!(down.outcome, CallOutcome::BackendFailed);
    assert_eq!(
        down.value,
        json!(
            "backend github failed before the call was sent: connection refused. The call did not run."
        )
    );
    let lost = send(&mut fx, 3, Reply::Unknown, 100);
    assert_eq!(lost.outcome, CallOutcome::Unknown);
    assert_eq!(
        lost.value,
        json!(
            "call 3 (github.get_me) was interrupted: outcome unknown. Check before you call it again."
        )
    );
    let long = send(&mut fx, 4, Reply::Ok(json!({"text": "é".repeat(20)})), 12);
    assert_eq!(
        long.value,
        json!("{\"text\":\"é\n[cut: showed 11 of 51 bytes. Full output: not kept by fleetd]")
    );
    let cut_err = send(&mut fx, 5, Reply::ToolError("x".repeat(30)), 10);
    assert!(cut_err.value.as_str().unwrap().starts_with("xxxxxxxxxx\n[cut: showed 10 of 30"));
    let states: Vec<String> = {
        let db = fx.fleet.db();
        let mut stmt = db.prepare("SELECT state FROM gateway_calls ORDER BY n").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    assert_eq!(states, ["done", "done", "unknown", "done", "done"]);
}

#[test]
fn recover_turns_every_sent_row_unknown() {
    let mut fx = fx();
    fx.grant("github.*");
    let c = call("github.get_me", json!({}));
    assert!(matches!(fx.claim(2, &c), Claimed::Send(_)));
    recover(&mut fx.fleet).unwrap();
    let a = answered(fx.claim(2, &c));
    assert_eq!(a.outcome, CallOutcome::Unknown);
    assert_eq!(answer_of(fx.fleet.db(), "pm/3/5/2").unwrap(), Some(a));
}

#[test]
fn check_two_finds_the_logged_call_in_an_open_codemode_step() {
    let mut fx = fx();
    let c = call("github.get_me", json!({"a": 1, "b": 2}));
    let step = fx.step("codemode");
    // The step is not in the replica yet: behind.
    let Logged::NotYet(m) = fx.logged(step, 1, &c).unwrap() else { panic!() };
    assert!(m.behind);
    assert!(matches!(m.stop(), Stop::Failed(_)));
    fx.sync();
    // Caught up and no gateway_call_started: not_logged once the wait ends.
    let Logged::NotYet(m) = fx.logged(step, 1, &c).unwrap() else { panic!() };
    assert!(!m.behind);
    let Stop::Refused(r) = m.stop() else { panic!() };
    assert_eq!(r.code, Code::NotLogged);
    fx.started(step, 1, &call("github.get_me", json!({"b": 2, "a": 1})));
    fx.sync();
    assert_eq!(fx.logged(step, 1, &c).unwrap(), Logged::Yes { epoch: 1 });
    let other = call("github.get_me", json!({"a": 2}));
    let Err(Stop::Refused(r)) = fx.logged(step, 1, &other) else { panic!() };
    assert!(r.message.contains("is logged as github.get_me with args_hash"), "{}", r.message);
    fx.completed(step);
    fx.sync();
    let Err(Stop::Refused(r)) = fx.logged(step, 1, &c) else { panic!() };
    assert!(r.message.contains("not an open codemode step"), "{}", r.message);
}

#[test]
fn check_two_refuses_a_call_in_a_step_that_is_not_codemode() {
    let mut fx = fx();
    let c = call("github.get_me", json!({}));
    let step = fx.step("bash");
    fx.started(step, 1, &c);
    fx.sync();
    let Err(Stop::Refused(r)) = fx.logged(step, 1, &c) else { panic!() };
    assert_eq!(r.code, Code::NotLogged);
}

#[test]
fn the_gate_refuses_under_the_kill_switch_and_a_hold() {
    let fx = fx();
    assert_eq!(gate(fx.fleet.db(), "pm"), Ok(()));
    fx.sql("INSERT INTO holds VALUES ('pm', 0, 'look')");
    let Err(Stop::Refused(r)) = gate(fx.fleet.db(), "pm") else { panic!() };
    assert_eq!(r.code, Code::AgentStopped);
    fx.sql("UPDATE fleet_state SET kill_switch = 1");
    let Err(Stop::Refused(r)) = gate(fx.fleet.db(), "pm") else { panic!() };
    assert!(r.message.contains("no tool call runs"));
}
