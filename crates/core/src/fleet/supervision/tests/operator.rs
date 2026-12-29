//! The operator's commands, the kill of one agent, and alert acks
//! (`fleetd/dashboard.md`, "Commands to agentd", "Kill and start",
//! "Alerts").

use super::{events, fx, kinds, name, ops, pair};
use crate::Seq;
use crate::fleet::supervision::acks::{self, AlertAcked};
use crate::fleet::supervision::{
    Command, OperatorOp, SupError, alerts, command, held, hold, kill, pending, start, stop,
    stopped, unkill,
};
use crate::fleet::{Actor, AgentName};

fn dash() -> Actor {
    Actor::Agent(AgentName::parse("dash").unwrap())
}

/// Agent `a`'s replica file, which these tests never make: not paused.
fn rep(dir: &tempfile::TempDir) -> std::path::PathBuf {
    crate::replica::file(dir.path(), "a")
}

#[test]
fn an_operator_command_is_by_operator_and_its_reason_names_the_actor() {
    let mut f = fx(&["a"]);
    let id = command(
        &mut f.db,
        &rep(&f.dir),
        &name("a"),
        OperatorOp::Pause,
        &dash(),
        "waiting on review",
    )
    .unwrap();
    command(&mut f.db, &rep(&f.dir), &name("a"), OperatorOp::Compact, &Actor::Operator, " ")
        .unwrap();
    let cmds = pending(f.db.db(), "a", 0).unwrap();
    let pause = Command {
        id,
        agent: Some("a".into()),
        op: "pause".into(),
        by: "operator".into(),
        reason: "agent:dash: waiting on review".into(),
    };
    assert_eq!(cmds[0], pause);
    assert_eq!((cmds[1].op.as_str(), cmds[1].reason.as_str()), ("compact", "operator"));
    let rows = events(&f.db);
    let queued = rows.iter().filter(|e| e.kind == "command_queued").collect::<Vec<_>>();
    assert_eq!((queued[0].actor.as_str(), queued[1].actor.as_str()), ("agent:dash", "operator"));
    // fleetd's own commands stay by fleetd.
    hold(&mut f.db, &name("a"), &Actor::Operator, "x").unwrap();
    assert_eq!(pending(f.db.db(), "a", 0).unwrap()[2].by, "fleetd");
    let e =
        command(&mut f.db, &rep(&f.dir), &name("zz"), OperatorOp::Pause, &dash(), "").unwrap_err();
    assert_eq!(e.code(), "not_found");
}

#[test]
fn an_operator_resume_is_refused_under_the_kill_switch_a_stop_or_a_hold() {
    let mut f = fx(&["a"]);
    let resume = |f: &mut super::Fx| {
        command(&mut f.db, &rep(&f.dir), &name("a"), OperatorOp::Resume, &Actor::Operator, "")
    };
    kill(&mut f.db, &Actor::Operator, "runaway").unwrap();
    stop(&mut f.db, &name("a"), &Actor::Operator, "wedged").unwrap();
    let n = ops(&f.db, "a").len();
    let e = resume(&mut f).unwrap_err();
    assert!(matches!(e, SupError::KillSwitch), "{e}");
    assert_eq!(
        (e.code(), e.hint().unwrap().as_str()),
        ("conflict", "turn it off first with 'daffy fleet unkill'")
    );
    unkill(&mut f.db, &Actor::Operator, "ok").unwrap();
    let e = resume(&mut f).unwrap_err();
    assert_eq!(e.to_string(), "a is stopped: wedged");
    assert_eq!(e.hint().unwrap(), "start it first with 'daffy fleet start a'");
    f.db.db().execute("DELETE FROM stops", []).unwrap();
    let e = resume(&mut f).unwrap_err();
    assert_eq!((e.to_string().as_str(), e.code()), ("a is held: wedged", "conflict"));
    assert_eq!(ops(&f.db, "a").len(), n, "a refused resume queues nothing");
    f.db.db().execute("DELETE FROM holds", []).unwrap();
    assert!(resume(&mut f).is_ok());
}

#[test]
fn a_stop_is_a_hold_and_a_start_releases_it() {
    let mut f = fx(&["a"]);
    assert!(stop(&mut f.db, &name("a"), &dash(), "wedged").unwrap());
    assert!(!stop(&mut f.db, &name("a"), &dash(), "twice").unwrap(), "stopped already");
    assert_eq!(stopped(f.db.db(), "a").unwrap().as_deref(), Some("wedged"));
    assert_eq!(held(f.db.db(), "a").unwrap().as_deref(), Some("wedged"));
    assert_eq!(ops(&f.db, "a"), [("pause".into(), "held: wedged".into())]);
    assert!(start(&mut f.db, &name("a"), &dash(), "fixed").unwrap());
    assert!(!start(&mut f.db, &name("a"), &dash(), "again").unwrap(), "not stopped");
    assert_eq!((stopped(f.db.db(), "a").unwrap(), held(f.db.db(), "a").unwrap()), (None, None));
    assert_eq!(ops(&f.db, "a").last().unwrap().0, "resume");
    let a = Some("a");
    assert_eq!(
        kinds(&f.db),
        [
            pair("agent_held", a),
            pair("command_queued", a),
            pair("agent_stopped", a),
            pair("agent_started", a),
            pair("agent_released", a),
            pair("command_queued", a),
        ]
    );
    let by_dash = events(&f.db).iter().filter(|e| e.actor == "agent:dash").count();
    assert_eq!(by_dash, 4, "each of the operator's rows has the actor");
    let e = stop(&mut f.db, &name("zz"), &dash(), "x").unwrap_err();
    assert_eq!(e.code(), "not_found");
}

#[test]
fn a_stop_of_a_held_agent_keeps_its_hold_and_a_start_under_the_kill_switch_stays_paused() {
    let mut f = fx(&["a"]);
    hold(&mut f.db, &name("a"), &Actor::Operator, "first").unwrap();
    stop(&mut f.db, &name("a"), &Actor::Operator, "then").unwrap();
    assert_eq!(held(f.db.db(), "a").unwrap().as_deref(), Some("first"));
    assert_eq!(ops(&f.db, "a").len(), 1, "one pause");
    kill(&mut f.db, &Actor::Operator, "k").unwrap();
    start(&mut f.db, &name("a"), &Actor::Operator, "go").unwrap();
    assert_eq!(ops(&f.db, "a").last().unwrap().0, "pause", "no resume while killed");
}

#[test]
fn an_alert_is_open_until_acked_and_a_new_one_is_open_again() {
    let mut f = fx(&["pm"]);
    let first = alerts::raise(&mut f.db, Some("pm"), "budget", "over").unwrap();
    let fleet = alerts::raise(&mut f.db, None, "disk_low", "full").unwrap();
    let open = |f: &super::Fx, a| {
        acks::open(f.db.db(), a).unwrap().into_iter().map(|o| o.seq).collect::<Vec<_>>()
    };
    assert_eq!(open(&f, None), [first, fleet]);
    assert_eq!(open(&f, Some("pm")), [first]);
    let acked = acks::ack(&mut f.db, &[first, first], &dash(), "known").unwrap();
    assert_eq!(acked, [first], "one ack per alert");
    assert_eq!(acks::ack(&mut f.db, &[first], &dash(), "again").unwrap(), []);
    assert_eq!(open(&f, None), [fleet]);
    let row = events(&f.db).into_iter().last().unwrap();
    assert_eq!((row.actor.as_str(), row.agent.as_deref()), ("agent:dash", Some("pm")));
    let payload: AlertAcked = row.payload().unwrap().unwrap();
    assert_eq!(payload, AlertAcked { alert_seq: first, note: "known".into() });
    let ack = &acks::acks(f.db.db(), Seq(0)).unwrap()[&first];
    assert_eq!((ack.by.as_str(), ack.note.as_str()), ("agent:dash", "known"));
    let again = alerts::raise(&mut f.db, Some("pm"), "budget", "over").unwrap();
    assert_eq!(open(&f, Some("pm")), [again], "same code, new row: open");
}

#[test]
fn an_ack_of_a_code_acks_every_open_alert_of_it_and_no_other() {
    let mut f = fx(&["pm"]);
    let one = alerts::raise(&mut f.db, None, "exe_proc_down", "down").unwrap();
    let two = alerts::raise(&mut f.db, None, "exe_proc_down", "still down").unwrap();
    let other = alerts::raise(&mut f.db, None, "disk_low", "full").unwrap();
    let theirs = alerts::raise(&mut f.db, Some("pm"), "exe_proc_down", "down").unwrap();
    let acked = acks::ack_code(&mut f.db, None, "exe_proc_down", &Actor::Fleetd, "back").unwrap();
    assert_eq!(acked, [one, two]);
    let open: Vec<_> =
        acks::open(f.db.db(), None).unwrap().into_iter().map(|o| o.seq).collect();
    assert_eq!(open, [other, theirs], "another code and an agent's alert stay open");
    let again = acks::ack_code(&mut f.db, None, "exe_proc_down", &Actor::Fleetd, "");
    assert!(again.unwrap().is_empty(), "acked already");
    let ack = &acks::acks(f.db.db(), Seq(0)).unwrap()[&one];
    assert_eq!((ack.by.as_str(), ack.note.as_str()), ("fleetd", "back"));
}

#[test]
fn an_ack_of_a_seq_that_is_no_alert_writes_nothing() {
    let mut f = fx(&["pm"]);
    let alert = alerts::raise(&mut f.db, Some("pm"), "budget", "over").unwrap();
    let n = events(&f.db).len();
    let e = acks::ack(&mut f.db, &[alert, Seq(1)], &Actor::Operator, "").unwrap_err();
    assert!(matches!(e, SupError::NoAlert { seq: 1 }), "{e}");
    assert_eq!(e.code(), "not_found");
    assert_eq!(events(&f.db).len(), n);
    assert_eq!(acks::open(f.db.db(), None).unwrap().len(), 1);
}
