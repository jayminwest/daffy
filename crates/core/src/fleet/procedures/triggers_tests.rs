//! The event triggers, the trigger URL's tokens and notify on a real
//! fleet.db (`fleetd/procedures.md`, "Triggers", "Trigger URL", "Notify").

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::follow::{Follow, Followed, follow};
use super::hook::{self, Gate};
use super::runner::{self, Terminal};
use super::store::transaction;
use super::triggers::{self, Queue};
use super::*;
use crate::fleet::supervision::{self, alerts};
use crate::fleet::{Actor, AgentName, Alert, BASE, DB, FleetDb, definitions, inbound};
use crate::procedure::journal::RunId;
use crate::procedure::passes::{self, End};
use crate::procedure::runs;
use crate::slack::tables::{self as slack, App, AppState};
use crate::{Clock, FakeClock, Seq};

const PM_DEF: &str =
    "name = \"pm\"\nidentity = \"you plan\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";
const QUIET: Duration = Duration::from_mins(5);

struct T {
    db: FleetDb,
    clock: Arc<FakeClock>,
    _dir: tempfile::TempDir,
}

fn fleet() -> T {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let mut db = FleetDb::open(&dir.path().join(DB), dyn_clock).unwrap();
    let schemas = [
        BASE,
        definitions::SCHEMA,
        SCHEMA,
        runs::SCHEMA,
        passes::SCHEMA,
        slack::SCHEMA,
        triggers::SCHEMA,
        supervision::SCHEMA,
    ];
    db.migrate(&schemas).unwrap();
    definitions::add(&mut db, AgentName::parse("pm").unwrap(), PM_DEF, "operator", "").unwrap();
    T { db, clock, _dir: dir }
}

impl T {
    fn add(&mut self, name: &str, extra: &str) {
        let text = format!(
            "export const meta = {{ name: \"{name}\", {extra} }};\n\
             export default async function (input) {{ return 1; }}\n"
        );
        add(&mut self.db, name, &text, &Actor::Operator, "", &Rules::default()).unwrap();
    }

    fn follow(&mut self, max_depth: u32) -> Followed {
        let f = Follow::new(true, max_depth, QUIET, "https://dash");
        follow(&mut self.db, &f, &mut || [7; 32]).unwrap()
    }

    fn end(&mut self, run: RunId, end: &Terminal) {
        transaction(&mut self.db, |tx| runner::finish(tx, run, end, End::Done, &Actor::Fleetd))
            .unwrap();
    }

    fn raise(&mut self, agent: &str, code: &str) {
        let alert = Alert { code: code.into(), text: "t".into(), seq: None };
        self.db.append(&Actor::Fleetd, Some(agent), &alert).unwrap();
    }

    /// What the alert pusher sends now (`title\nbody`), each row handled.
    fn pushed(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        let now = self.db.clock().now();
        while let Some(d) = alerts::next(self.db.db(), QUIET, now).unwrap() {
            if d.push {
                out.push(format!("{}\n{}", d.title(), d.body()));
            }
            alerts::done(&mut self.db, &d).unwrap();
        }
        out
    }

    fn kinds(&self, kind: &str) -> Vec<Value> {
        let all = self.db.events(Seq(0), 1000).unwrap();
        all.into_iter()
            .filter(|e| e.kind == kind)
            .map(|e| serde_json::from_str(&e.payload).unwrap())
            .collect()
    }
}

fn failed() -> Terminal {
    Terminal::Failed { code: "script_error".into(), message: "boom".into() }
}

#[test]
fn the_schema_only_adds() {
    assert_eq!(triggers::SCHEMA.non_additive(), None);
}

fn gate(t: &T, name: &str, token: &str) -> Gate {
    hook::gate(t.db.db(), name, token).unwrap()
}

#[test]
fn a_token_opens_its_procedure_s_url_until_it_is_revoked() {
    let mut t = fleet();
    t.add("ci", "trigger: { url: true }");
    t.add("quiet", "");
    let op = Actor::Operator;
    let tok = hook::add_token(&mut t.db, "ci", &op, &[1; 32], 2).unwrap();
    assert_eq!((&tok.token[..4], tok.token.len(), &tok.token[..8]), ("dfp_", 47, &*tok.prefix));
    assert_eq!(gate(&t, "ci", &tok.token), Gate::Open);
    assert_eq!(gate(&t, "ci", "dfp_wrong"), Gate::Unauthorized);
    assert_eq!(gate(&t, "nope", &tok.token), Gate::Unauthorized);
    // Another procedure's token is no token of this one.
    let other = hook::add_token(&mut t.db, "quiet", &op, &[2; 32], 2).unwrap();
    assert_eq!(gate(&t, "ci", &other.token), Gate::Unauthorized);
    assert_eq!(gate(&t, "quiet", &other.token), Gate::Off, "url = false");
    set_enabled(&mut t.db, "ci", false, &op).unwrap();
    assert_eq!(gate(&t, "ci", &tok.token), Gate::Off);
}

#[test]
fn tokens_are_capped_revoked_by_prefix_and_never_stored_as_text() {
    let mut t = fleet();
    t.add("ci", "trigger: { url: true }");
    let op = Actor::Operator;
    let tok = hook::add_token(&mut t.db, "ci", &op, &[1; 32], 2).unwrap();
    hook::add_token(&mut t.db, "ci", &op, &[3; 32], 2).unwrap();
    let full = hook::add_token(&mut t.db, "ci", &op, &[4; 32], 2).unwrap_err();
    assert_eq!(full.code(), "conflict");
    hook::revoke_token(&mut t.db, "ci", &tok.prefix, &op).unwrap();
    assert_eq!(gate(&t, "ci", &tok.token), Gate::Unauthorized);
    assert_eq!(
        hook::revoke_token(&mut t.db, "ci", &tok.prefix, &op).unwrap_err().code(),
        "not_found"
    );
    let rows = hook::tokens(t.db.db(), "ci").unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].revoked_at.is_some(), rows[1].revoked_at.is_some()), (true, false));
    assert_eq!(t.kinds("proc_token_added").len(), 2);
    assert_eq!(t.kinds("proc_token_revoked").len(), 1);
    // fleetd keeps no token text.
    let n: i64 =
        t.db.db()
            .query_row("SELECT COUNT(*) FROM procedure_tokens WHERE hash = ?1", [&tok.token], |r| {
                r.get(0)
            })
            .unwrap();
    assert_eq!(n, 0);
}

#[test]
fn a_hundred_refused_requests_write_one_row_per_quiet() {
    let mut t = fleet();
    t.add("ci", "trigger: { url: true }");
    for i in 0..100 {
        hook::url_refused(&mut t.db, &format!("stranger-{i}"), "unauthorized", QUIET).unwrap();
        hook::url_refused(&mut t.db, "ci", "unauthorized", QUIET).unwrap();
    }
    hook::url_refused(&mut t.db, "", "rate", QUIET).unwrap();
    let rows = t.kinds("proc_url_refused");
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0]["procedure"], "");
    assert_eq!(rows[1]["procedure"], "ci");
    t.clock.advance(QUIET + Duration::from_secs(1));
    assert!(hook::url_refused(&mut t.db, "", "unauthorized", QUIET).unwrap());
}

#[test]
fn an_alert_starts_the_procedure_that_follows_its_code_once() {
    let mut t = fleet();
    t.raise("pm", "agent_down");
    assert!(t.follow(3).runs.is_empty(), "no procedure follows it yet");
    t.add("triage", "trigger: { fleet: [{ kind: \"alert\", code: \"agent_down\" }] }");
    t.add("other", "trigger: { fleet: [{ kind: \"alert\", code: \"disk_low\", agent: \"pm\" }] }");
    t.raise("pm", "agent_down");
    let done = t.follow(3);
    assert_eq!(done.runs.len(), 1, "{done:?}");
    let r = run(t.db.db(), done.runs[0].0).unwrap();
    assert_eq!((r.procedure.as_str(), r.trigger.as_str(), r.depth), ("triage", "fleet", 0));
    assert_eq!(r.input["trigger"]["kind"], "fleet");
    assert_eq!(r.input["event"]["kind"], "alert");
    assert_eq!(r.input["event"]["agent"], "pm");
    assert_eq!(r.input["event"]["payload"]["code"], "agent_down");
    assert!(t.follow(3).runs.is_empty(), "each row once");
}

#[test]
fn a_failed_run_alerts_and_notifies_its_agent_and_the_chain_stops_at_max_depth() {
    let mut t = fleet();
    t.add("a", "notify: { failed: [\"agent:pm\"] }");
    t.add(
        "b",
        "trigger: { fleet: [{ kind: \"alert\", code: \"proc_failed\" }] }, notify: { failed: [] }",
    );
    let run1 = queue(&mut t.db, &start("a"), 3).unwrap();
    t.follow(1);
    t.end(run1, &failed());
    let done = t.follow(1);
    assert_eq!(done.pushes, 0, "notify.failed has no operator: {done:?}");
    assert!(done.inbound);
    let alerts = t.kinds("alert");
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0]["code"], "proc_failed");
    assert_eq!(alerts[0]["run"], run1.0);
    let items = inbound::pending(t.db.db(), "pm", 10).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].family, "procedure");
    assert_eq!(items[0].event["status"], "failed");
    assert_eq!(items[0].event["error_code"], "script_error");
    let item = notify::item(&items[0].event).unwrap();
    assert_eq!(item.source.as_str(), "procedure:a");
    assert!(item.body.contains("failed: script_error: boom"), "{}", item.body);
    // The alert of run 1 (depth 0) would start b at depth 1: past maxDepth 1.
    let chain = t.follow(1);
    assert_eq!(chain.runs, Vec::<RunId>::new());
    let refused = t.kinds("run_refused");
    assert_eq!(refused.len(), 1);
    assert_eq!(
        (refused[0]["procedure"].as_str(), refused[0]["code"].as_str()),
        (Some("b"), Some("too_deep"))
    );
}

#[test]
fn the_operator_gets_a_push_only_when_notify_names_them() {
    let mut t = fleet();
    t.add("a", "notify: { succeeded: [\"operator\"] }");
    let run1 = queue(&mut t.db, &start("a"), 3).unwrap();
    t.end(run1, &Terminal::Succeeded(json!({ "ok": "x".repeat(600) })));
    assert_eq!(t.follow(3).pushes, 1);
    let rows = t.kinds("proc_push");
    assert_eq!((rows[0]["procedure"].as_str(), &rows[0]["run"]), (Some("a"), &json!(run1.0)));
    let pushed = t.pushed();
    assert_eq!(pushed.len(), 1, "{pushed:?}");
    let (title, body) = pushed[0].split_once('\n').unwrap();
    assert_eq!(title, "daffy proc a: succeeded");
    assert!(body.starts_with("run 1: {\"ok\":\"xxx"), "{body}");
    assert!(body.ends_with(". https://dash/runs/1"), "{body}");
    assert!(t.kinds("alert").is_empty(), "no alert for a success");
}

/// daffy-c785a4: the operator's push is a row the alert pusher sends, so
/// its `alert_quiet` is stored, and a failed run is one push, not two.
#[test]
fn a_failed_run_is_one_push_and_alert_quiet_holds_per_procedure_and_status() {
    let mut t = fleet();
    t.add("a", "notify: { failed: [\"operator\"], succeeded: [\"operator\"] }");
    t.add("b", "notify: { failed: [\"operator\"] }");
    let end = |t: &mut T, name: &str, how: &Terminal| {
        let run = queue(&mut t.db, &start(name), 3).unwrap();
        t.follow(1);
        t.end(run, how);
        t.follow(1);
    };
    end(&mut t, "a", &failed());
    assert_eq!(t.kinds("alert")[0]["code"], "proc_failed");
    let first = t.pushed();
    assert_eq!(first.len(), 1, "the proc_push only: {first:?}");
    assert!(first[0].starts_with("daffy proc a: failed\nrun 1: script_error: boom."), "{first:?}");
    t.clock.advance(Duration::from_mins(1));
    end(&mut t, "a", &failed());
    end(&mut t, "a", &Terminal::Succeeded(json!(1)));
    end(&mut t, "b", &failed());
    let titles: Vec<String> =
        t.pushed().iter().map(|p| p.lines().next().unwrap().to_owned()).collect();
    assert_eq!(titles, ["daffy proc a: succeeded", "daffy proc b: failed"], "a: failed is quiet");
    t.clock.advance(QUIET);
    end(&mut t, "a", &failed());
    assert_eq!(t.pushed().len(), 1, "past alert_quiet");
}

#[test]
fn the_save_refuses_a_bad_regex_and_a_procedure_that_follows_its_own_end() {
    let mut t = fleet();
    let text = "export const meta = { name: \"a\", trigger: { fleet: [{ kind: \"run_ended\", procedure: \"a\" }] } };\n\
                export default async function (input) { return 1; }\n";
    let e = add(&mut t.db, "a", text, &Actor::Operator, "", &Rules::default()).unwrap_err();
    assert!(e.to_string().contains("trigger.fleet[0].procedure"), "{e}");
    register_slack(&t.db);
    let text = "export const meta = { name: \"a\", trigger: { slack: [{ agent: \"pm\", channel: \"C1\", match: \"(\" }] } };\n\
                export default async function (input) { return 1; }\n";
    let e = add(&mut t.db, "a", text, &Actor::Operator, "", &Rules::default()).unwrap_err();
    assert!(e.to_string().contains("trigger.slack[0].match"), "{e}");
}

fn register_slack(db: &FleetDb) {
    let app = App {
        agent: "pm".into(),
        app_id: "A1".into(),
        client_id: "c".into(),
        client_secret: "s".into(),
        signing_secret: "g".into(),
        bot_user_id: Some("UBOT".into()),
        installed_by: None,
        state: AppState::Created,
    };
    slack::insert_app(db.db(), &app).unwrap();
    slack::set_registered(db.db(), "pm").unwrap();
}

#[test]
fn a_slack_message_in_the_channel_that_matches_starts_one_run() {
    let mut t = fleet();
    register_slack(&t.db);
    t.add("deploys", "trigger: { slack: [{ agent: \"pm\", channel: \"C1\", match: \"deploy (failed|broke)\" }] }");
    let q = Queue { max_depth: 3, quiet: QUIET };
    let mut slack_event = |ev: Value| {
        transaction(&mut t.db, |tx| triggers::slack(tx, ("pm", "UBOT"), &ev, q, &mut || [1; 32]))
            .unwrap()
            .runs
            .len()
    };
    let msg = |channel: &str, user: &str, text: &str| json!({ "type": "message", "channel": channel, "user": user, "text": text, "ts": "1.2" });
    assert_eq!(slack_event(msg("C1", "UP", "the deploy failed again")), 1);
    assert_eq!(slack_event(msg("C2", "UP", "deploy failed")), 0, "another channel");
    assert_eq!(slack_event(msg("C1", "UP", "deploy went fine")), 0, "no match");
    assert_eq!(slack_event(msg("C1", "UBOT", "deploy failed")), 0, "its own bot's");
    let mut edited = msg("C1", "UP", "deploy failed");
    edited["subtype"] = json!("message_changed");
    assert_eq!(slack_event(edited), 0, "a subtype Addressed drops");
    let r = run(t.db.db(), 1).unwrap();
    assert_eq!((r.trigger.as_str(), r.input["trigger"]["agent"].as_str()), ("slack", Some("pm")));
    assert_eq!(r.input["event"]["text"], "the deploy failed again");
}

fn start(name: &str) -> Start<'_> {
    Start {
        procedure: name,
        trigger: "manual",
        actor: &Actor::Operator,
        input: json!({}),
        depth: 0,
        seed: [0; 32],
    }
}
