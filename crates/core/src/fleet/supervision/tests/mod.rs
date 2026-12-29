//! The switches, the commands, the status table and the alert cursor on a
//! real `fleet.db` and replica, no HTTP.

use std::sync::Arc;
use std::time::Duration;

use super::alerts::{self, Due};
use super::status::{
    Inputs, Status, Unit, agent_down, raises_down, replica_view, status, upstream, vms,
};
use super::*;
use crate::fleet::{Alert, BASE, FleetEvent};
use crate::log::payloads::{AgentPaused, AlertCode, AlertRaised, PauseBy};
use crate::log::{EventKind, NewEvent, Store};
use crate::replica::{After, Replica, batch};
use crate::{Clock, FakeClock, Timestamp};

mod agent_scope;
mod backlog;
mod children;
mod fold;
mod folding;
mod listing;
mod operator;
mod poisoned;

const PM: &str = "name = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";

struct Fx {
    dir: tempfile::TempDir,
    clock: Arc<FakeClock>,
    db: FleetDb,
}

fn fx(agents: &[&str]) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let c: Arc<dyn Clock> = clock.clone();
    let mut db = FleetDb::open(&dir.path().join("fleet.db"), c).unwrap();
    db.migrate(&[BASE, definitions::SCHEMA, SCHEMA]).unwrap();
    for a in agents {
        let text = PM.replace("\"pm\"", &format!("\"{a}\""));
        definitions::add(&mut db, name(a), &text, "operator", "").unwrap();
    }
    Fx { dir, clock, db }
}

fn name(a: &str) -> AgentName {
    AgentName::parse(a).unwrap()
}

fn events(db: &FleetDb) -> Vec<FleetEvent> {
    db.events(Seq(0), 1000).unwrap()
}

fn kinds(db: &FleetDb) -> Vec<(String, Option<String>)> {
    let skip = ["definition_saved"];
    events(db)
        .into_iter()
        .filter(|e| !skip.contains(&e.kind.as_str()))
        .map(|e| (e.kind, e.agent))
        .collect()
}

fn ops(db: &FleetDb, agent: &str) -> Vec<(String, String)> {
    pending(db.db(), agent, 0).unwrap().into_iter().map(|c| (c.op, c.reason)).collect()
}

fn pair(k: &str, a: Option<&str>) -> (String, Option<String>) {
    (k.into(), a.map(str::to_owned))
}

#[test]
fn the_schema_only_adds() {
    assert_eq!(SCHEMA.non_additive(), None);
}

#[test]
fn the_kill_switch_event_comes_first_and_every_agent_gets_a_pause() {
    let mut f = fx(&["a", "b"]);
    assert!(kill(&mut f.db, &Actor::Operator, "runaway").unwrap());
    assert!(!kill(&mut f.db, &Actor::Operator, "again").unwrap(), "a second kill writes nothing");
    assert!(kill_switch(f.db.db()).unwrap());
    assert_eq!(
        kinds(&f.db),
        [
            pair("kill_switch_set", None),
            pair("command_queued", Some("a")),
            pair("command_queued", Some("b")),
        ]
    );
    assert_eq!(ops(&f.db, "a"), [("pause".into(), "kill switch: runaway".into())]);
    let set: KillSwitchSet = events(&f.db)[2].payload().unwrap().unwrap();
    assert_eq!(set.reason, "runaway");
}

#[test]
fn unkill_resumes_every_agent_but_a_held_one() {
    let mut f = fx(&["a", "b"]);
    kill(&mut f.db, &Actor::Operator, "x").unwrap();
    assert!(hold(&mut f.db, &name("b"), &Actor::Operator, "debugging").unwrap());
    assert!(unkill(&mut f.db, &Actor::Operator, "done").unwrap());
    assert!(!unkill(&mut f.db, &Actor::Operator, "done").unwrap());
    assert!(!kill_switch(f.db.db()).unwrap());
    let last = |a| ops(&f.db, a).last().cloned().unwrap();
    assert_eq!(last("a"), ("resume".into(), "kill switch cleared".into()));
    assert_eq!(last("b"), ("pause".into(), "held: debugging".into()));
}

#[test]
fn hold_and_release_queue_a_pause_and_a_resume() {
    let mut f = fx(&["a"]);
    let e = hold(&mut f.db, &name("zz"), &Actor::Operator, "x").unwrap_err();
    assert_eq!(e.code(), "not_found");
    assert!(hold(&mut f.db, &name("a"), &Actor::Operator, "why").unwrap());
    assert!(!hold(&mut f.db, &name("a"), &Actor::Operator, "twice").unwrap());
    assert_eq!(held(f.db.db(), "a").unwrap().as_deref(), Some("why"));
    assert!(release(&mut f.db, &name("a"), &Actor::Operator, "ok").unwrap());
    assert!(!release(&mut f.db, &name("a"), &Actor::Operator, "ok").unwrap());
    assert_eq!(held(f.db.db(), "a").unwrap(), None);
    assert_eq!(
        kinds(&f.db),
        [
            pair("agent_held", Some("a")),
            pair("command_queued", Some("a")),
            pair("agent_released", Some("a")),
            pair("command_queued", Some("a")),
        ]
    );
    // A release while the kill switch is on keeps the agent paused.
    hold(&mut f.db, &name("a"), &Actor::Operator, "again").unwrap();
    kill(&mut f.db, &Actor::Operator, "k").unwrap();
    release(&mut f.db, &name("a"), &Actor::Operator, "r").unwrap();
    assert_eq!(ops(&f.db, "a").last().unwrap().0, "pause");
}

#[test]
fn an_ack_applies_once_and_an_acked_command_is_not_sent_again() {
    let mut f = fx(&["a", "b"]);
    kill(&mut f.db, &Actor::Operator, "x").unwrap();
    let cmds = pending(f.db.db(), "a", 0).unwrap();
    assert_eq!(cmds.len(), 1);
    let id = cmds[0].id;
    assert_eq!(pending(f.db.db(), "a", id).unwrap(), [], "after is a cursor");
    assert!(!ack(&mut f.db, "b", id, Seq(3)).unwrap(), "not b's command");
    assert!(!ack(&mut f.db, "a", 999, Seq(3)).unwrap());
    assert!(ack(&mut f.db, "a", id, Seq(7)).unwrap());
    assert!(ack(&mut f.db, "a", id, Seq(8)).unwrap(), "a second ack is fine");
    assert_eq!(pending(f.db.db(), "a", 0).unwrap(), []);
    let applied: Vec<CommandApplied> =
        events(&f.db).iter().filter_map(|e| e.payload().unwrap()).collect();
    assert_eq!(applied, [CommandApplied { id, op: "pause".into(), seq: Seq(7) }]);
    let by = events(&f.db).into_iter().last().unwrap().actor;
    assert_eq!(by, "agent:a");
}

fn inputs() -> Inputs {
    Inputs {
        vm: Some("running".into()),
        unit: None,
        restarts: 0,
        last_contact: FakeClock::START,
        heard: true,
        now: FakeClock::START,
        silent_after: Duration::from_secs(90),
        rejected: false,
        stopped: false,
        held: false,
        paused: false,
        waiting: None,
        working: false,
    }
}

#[test]
fn status_takes_the_first_row_that_holds() {
    let all = Inputs {
        vm: Some("stopped".into()),
        unit: Some(Unit { active_state: "failed".into(), ..Unit::default() }),
        restarts: 5,
        now: FakeClock::START.saturating_add(Duration::from_secs(91)),
        rejected: true,
        stopped: true,
        held: true,
        paused: true,
        waiting: Some(waiting()),
        working: true,
        ..inputs()
    };
    let mut i = all;
    let mut seen = Vec::new();
    for step in 0..=10 {
        seen.push(status(&i).to_string());
        match step {
            0 => i.vm = Some("running".into()),
            1 => i.stopped = false,
            2 => i.unit = None,
            3 => i.restarts = 2,
            4 => i.now = FakeClock::START,
            5 => i.rejected = false,
            6 => i.held = false,
            7 => i.paused = false,
            8 => i.waiting = None,
            _ => i.working = false,
        }
    }
    let want = [
        "vm_stopped",
        "stopped",
        "failed",
        "crash_loop",
        "silent",
        "rejected",
        "held",
        "paused",
        "waiting",
        "working",
        "idle",
    ];
    assert_eq!(seen, want);
    assert!(Status::Silent.is_down() && !Status::Held.is_down() && !Status::Stopped.is_down());
    assert_eq!(status(&Inputs { vm: None, ..inputs() }), Status::Idle, "unknown VM state");
}

/// A wait on `anthropic`, three tries in.
fn waiting() -> Waiting {
    Waiting { upstream: "anthropic".into(), since: FakeClock::START, tries: 3 }
}

#[test]
fn a_step_in_flight_that_waits_on_a_down_upstream_is_waiting() {
    let wait = waiting();
    let i = Inputs { working: true, waiting: Some(wait.clone()), ..inputs() };
    let st = status(&i);
    assert_eq!(st, Status::Waiting(wait));
    assert_eq!((st.to_string().as_str(), st.rank()), ("waiting", 8));
    assert!(!st.is_down() && !raises_down(&i, &st), "a wait needs no operator");
    // No step in flight, or no failed call: working.
    assert_eq!(status(&Inputs { working: false, ..i.clone() }), Status::Idle);
    assert_eq!(status(&Inputs { waiting: None, ..i }), Status::Working);
}

#[test]
fn exe_dev_answers_parse() {
    let u = Unit::parse(
        "ActiveState=failed\nSubState=failed\nResult=exit-code\nNRestarts=4\nExecMainStatus=7\n",
    );
    assert_eq!((u.failed(), u.n_restarts, u.exec_main_status), (true, 4, 7));
    let v = vms(r#"{"vms":[{"name":"pm","status":"running","tags":["daffy"]},{"name":"x"}]}"#);
    assert_eq!(v.unwrap().into_iter().collect::<Vec<_>>(), [("pm".into(), "running".into())]);
    let v = vms(r#"[{"vm_name":"pm","state":"stopped"}]"#).unwrap();
    assert_eq!(v["pm"], "stopped");
    // As exe.dev answers (some 35 fields per VM, lists among them).
    let live = r#"{"vms":[{"access":{},"domains":[],"share_links":[],"status":"running",
        "tags":["daffy-agent"],"vm_name":"pm","allocated_cpus":2}]}"#;
    assert_eq!(vms(live).unwrap()["pm"], "running");
    assert!(vms("pm running").is_err());
    assert!(vms("{}").is_err());
}

#[test]
fn an_agent_down_alert_names_the_exit_code_and_the_action() {
    let u = Unit { active_state: "failed".into(), exec_main_status: 7, ..Unit::default() };
    let text = agent_down("pm", &Status::Failed, Some(&u), "line 1\nline 2\n");
    assert!(text.contains("exited with 7 (db_corrupt)"), "{text}");
    assert!(text.contains("daffy restore pm"), "{text}");
    assert!(text.ends_with("Last lines:\nline 1\nline 2"), "{text}");
    let limit = Unit { result: "start-limit-hit".into(), ..u };
    assert!(agent_down("pm", &Status::Failed, Some(&limit), "").contains("start limit"));
    assert!(agent_down("pm", &Status::Silent, None, "").contains("is silent"));
}

/// An agent log `pm` and its replica in `f.dir`.
fn replicate(f: &Fx, log: &Store) -> std::path::PathBuf {
    let path = crate::replica::file(f.dir.path(), "pm");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut replica = if path.exists() {
        Replica::open(&path, f.clock.clone()).unwrap()
    } else {
        Replica::create(&path, 1, f.clock.clone()).unwrap()
    };
    let row = replica.row().unwrap();
    let after = After { seq: row.replicated_seq, hash: row.last_hash };
    replica.accept("pm", &batch(log, &after, 1 << 20).unwrap()).unwrap();
    path
}

fn raise_in(log: &mut Store, code: AlertCode, text: &str) {
    let a = AlertRaised { code, text: text.into() };
    log.append(NewEvent::new(EventKind::AlertRaised(a))).unwrap();
}

#[test]
fn each_replica_alert_becomes_one_row_and_the_view_reads_the_projection() {
    let mut f = fx(&["pm"]);
    let mut log = Store::create(&f.dir.path().join("agent.db"), "pm", f.clock.clone()).unwrap();
    let missing = crate::replica::file(f.dir.path(), "pm");
    assert_eq!(alerts::scan(&mut f.db, &name("pm"), &missing).unwrap(), 0);
    assert_eq!(replica_view(&missing).unwrap().replicated_seq, Seq(0));
    raise_in(&mut log, AlertCode::Poisoned, "step 4 poisoned");
    let paused = AgentPaused { by: PauseBy::Agentd, reason: "poisoned".into() };
    log.append(NewEvent::new(EventKind::AgentPaused(paused))).unwrap();
    let path = replicate(&f, &log);
    assert_eq!(alerts::scan(&mut f.db, &name("pm"), &path).unwrap(), 1);
    assert_eq!(alerts::scan(&mut f.db, &name("pm"), &path).unwrap(), 0, "once per event");
    raise_in(&mut log, AlertCode::DiskLow, "disk");
    replicate(&f, &log);
    assert_eq!(alerts::scan(&mut f.db, &name("pm"), &path).unwrap(), 1);
    let rows: Vec<Alert> = events(&f.db).iter().filter_map(|e| e.payload().unwrap()).collect();
    assert_eq!(rows[0].code, "poisoned");
    assert_eq!((rows[0].text.as_str(), rows[0].seq), ("step 4 poisoned", Some(Seq(1))));
    assert_eq!(rows[1].code, "disk_low");
    let view = replica_view(&path).unwrap();
    assert!(view.paused && !view.working);
    assert_eq!((view.replicated_seq, view.last_contact), (Seq(3), Some(FakeClock::START)));
}

fn due(db: &FleetDb) -> Option<Due> {
    alerts::next(db.db(), Duration::from_mins(10), db.clock().now()).unwrap()
}

#[test]
fn the_same_code_from_one_agent_within_alert_quiet_is_pushed_once() {
    let mut f = fx(&["pm"]);
    alerts::raise(&mut f.db, Some("pm"), "agent_down", "down 1").unwrap();
    f.clock.advance(Duration::from_mins(1));
    alerts::raise(&mut f.db, Some("pm"), "agent_down", "down 2").unwrap();
    alerts::raise(&mut f.db, None, "agent_down", "fleet").unwrap();
    f.clock.advance(Duration::from_mins(10));
    alerts::raise(&mut f.db, Some("pm"), "agent_down", "down 3").unwrap();
    let mut pushed = Vec::new();
    while let Some(d) = due(&f.db) {
        if d.push {
            pushed.push(format!("{}\n{}", d.title(), d.text));
        }
        alerts::done(&mut f.db, &d).unwrap();
    }
    assert_eq!(
        pushed,
        [
            "daffy pm: agent_down\ndown 1",
            "daffy fleet: agent_down\nfleet",
            "daffy pm: agent_down\ndown 3"
        ]
    );
    // The cursor is in the DB: nothing is due again.
    assert_eq!(due(&f.db), None);
}

/// daffy-0291: each row's delivery is in `fleet.db`: pending, failed with
/// the error and the tries, then pushed or quiet.
#[test]
fn each_alert_row_records_its_delivery() {
    use alerts::{Delivery, State};
    let mut f = fx(&["pm"]);
    let one = alerts::raise(&mut f.db, Some("pm"), "budget", "first").unwrap();
    let two = alerts::raise(&mut f.db, Some("pm"), "budget", "second").unwrap();
    let get = |f: &Fx, seq| alerts::deliveries(f.db.db(), Seq(0)).unwrap().remove(&seq);
    assert_eq!(get(&f, one), None, "pending: no row");
    let d = due(&f.db).unwrap();
    alerts::failed(&mut f.db, &d, "notify answered 502: \n").unwrap();
    f.clock.advance(Duration::from_secs(2));
    alerts::failed(&mut f.db, &d, &"x".repeat(600)).unwrap();
    let failed = get(&f, one).unwrap();
    assert_eq!(
        (failed.state, failed.tries, failed.error.map(|e| e.len())),
        (State::Failed, 2, Some(500))
    );
    assert_eq!(due(&f.db).unwrap().seq, one, "a failed row stays first in line");
    alerts::done(&mut f.db, &d).unwrap();
    let pushed = get(&f, one).unwrap();
    let at = Some(Timestamp(FakeClock::START.as_millis() + 2000));
    assert_eq!(pushed, Delivery { state: State::Pushed, at, tries: 3, error: None });
    let d = due(&f.db).unwrap();
    assert!(!d.push);
    alerts::done(&mut f.db, &d).unwrap();
    assert_eq!(get(&f, two).unwrap().state, State::Quiet);
    assert_eq!(get(&f, two).unwrap().tries, 0);
    assert_eq!(alerts::deliveries(f.db.db(), Seq(two.get() + 1)).unwrap().len(), 0);
}

/// A body over `BODY_MAX` is cut at a char boundary, names its row, and says
/// where the whole text is; a rejected row moves the cursor, so the next row
/// is due.
#[test]
fn a_long_body_is_cut_and_a_rejected_row_is_passed() {
    use alerts::{BODY_MAX, State};
    let mut f = fx(&["pm"]);
    let text = "é".repeat(BODY_MAX);
    let one = alerts::raise(&mut f.db, Some("pm"), "paused", &text).unwrap();
    let two = alerts::raise(&mut f.db, None, "exe_api_down", "short").unwrap();
    let d = due(&f.db).unwrap();
    let body = d.body();
    assert!(body.len() <= BODY_MAX, "the body is cut: {}", body.len());
    assert!(body.ends_with("cut: daffy fleet alerts)"), "{body}");
    assert!(body.contains(&format!("(alert {} pm paused ", one.get())), "{body}");
    let head = &body[..body.find("\n… (alert ").expect("the cut names the row")];
    assert!(text.starts_with(head), "the cut is a prefix of the text, at a char boundary");
    assert!(head.len() > BODY_MAX / 2, "the text keeps most of the body: {}", head.len());
    alerts::rejected(&mut f.db, &d, "notify answered 400: too long").unwrap();
    let got = alerts::deliveries(f.db.db(), Seq(0)).unwrap().remove(&one).unwrap();
    assert_eq!((got.state, got.tries), (State::Rejected, 1));
    let next = due(&f.db).unwrap();
    assert_eq!((next.seq, next.body()), (two, "short".to_owned()));
}

/// Rows handled before migration 2 are `done`; later ones have no row.
#[test]
fn rows_handled_before_deliveries_were_recorded_are_done() {
    let dir = tempfile::tempdir().unwrap();
    let c: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut db = FleetDb::open(&dir.path().join("fleet.db"), c).unwrap();
    let v1 = Schema { feature: SCHEMA.feature, migrations: &SCHEMA.migrations[..1] };
    db.migrate(&[BASE, v1]).unwrap();
    let old = alerts::raise(&mut db, None, "disk_low", "a").unwrap();
    // The cursor write by hand: the pusher's own reads need `alert_acks`,
    // which migration 3 makes.
    db.transaction(|tx| {
        tx.db().execute("UPDATE alert_cursor SET seq = ?1", [i64::try_from(old.get()).unwrap()])?;
        Ok(())
    })
    .unwrap();
    let new = alerts::raise(&mut db, None, "disk_low", "b").unwrap();
    db.migrate(&[BASE, SCHEMA]).unwrap();
    let sent = alerts::deliveries(db.db(), Seq(0)).unwrap();
    assert_eq!(sent[&old].state, alerts::State::Done);
    assert!(!sent.contains_key(&new));
}

/// `fleetd/supervision.md`: a fleetd alert repeated within `alert_quiet`
/// writes no row (daffy-35cc); a replica alert does (the test above).
#[test]
fn raise_quiet_writes_one_row_per_alert_quiet() {
    let mut f = fx(&["pm"]);
    let quiet = Duration::from_mins(10);
    let raised = |f: &mut Fx, agent, code| {
        alerts::raise_quiet(&mut f.db, agent, code, "t", quiet).unwrap().is_some()
    };
    assert!(raised(&mut f, Some("pm"), "slack_bad_signature"));
    f.clock.advance(Duration::from_mins(9));
    assert!(!raised(&mut f, Some("pm"), "slack_bad_signature"));
    f.clock.advance(Duration::from_mins(2));
    assert!(raised(&mut f, Some("pm"), "slack_bad_signature"));
    // An alert on the fleet (no agent) has its own quiet time.
    assert!(raised(&mut f, None, "disk_low"));
    assert!(!raised(&mut f, None, "disk_low"));
    assert!(raised(&mut f, Some("pm"), "disk_low"));
}

#[test]
fn a_rejection_lasts_until_a_push_is_accepted() {
    let mut f = fx(&["pm"]);
    assert_eq!(rejection(f.db.db(), "pm").unwrap(), None);
    rejected(&mut f.db, "pm", "stale_epoch", Timestamp(5)).unwrap();
    assert_eq!(rejection(f.db.db(), "pm").unwrap().as_deref(), Some("stale_epoch"));
    accepted(&mut f.db, "pm").unwrap();
    assert_eq!(rejection(f.db.db(), "pm").unwrap(), None);
}

#[test]
fn the_upstream_is_the_latest_call_that_reported_one_after_since() {
    let mut f = fx(&["pm"]);
    f.db.migrate(&[BASE, definitions::SCHEMA, SCHEMA, crate::proxy::SCHEMA]).unwrap();
    let insert = |agent: &str, at: i64, reported: Option<&str>| {
        f.db.db()
            .execute(
                "INSERT INTO model_calls (agent, step_id, started_at, model, request_hash, bytes,
                                          upstream)
                 VALUES (?1, 1, ?2, 'm', 'h', 1, ?3)",
                rusqlite::params![agent, at, reported],
            )
            .unwrap();
    };
    insert("pm", 1_000, None);
    insert("pm", 2_000, Some("Anthropic"));
    insert("pm", 3_000, Some("Bedrock"));
    insert("pm/lead", 9_000, Some("Anthropic"));
    assert_eq!(upstream(f.db.db(), "pm", None).unwrap().as_deref(), Some("Bedrock"));
    assert_eq!(
        upstream(f.db.db(), "pm", Some(Timestamp(2_500))).unwrap().as_deref(),
        Some("Bedrock")
    );
    assert_eq!(upstream(f.db.db(), "pm", Some(Timestamp(3_000))).unwrap(), None, "nothing after");
    assert_eq!(upstream(f.db.db(), "nope", None).unwrap(), None, "no such path");
}
