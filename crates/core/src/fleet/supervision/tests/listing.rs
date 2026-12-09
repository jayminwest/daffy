//! `listing::rows`: the alert and `proc_push` rows the operator reads,
//! each with its delivery and ack (daffy-e0d2d1).

use std::time::Duration;

use super::super::listing::{self, Which};
use super::*;
use crate::fleet::procedures::notify::ProcPush;
use crate::procedure::journal::RunId;

fn push(f: &mut Fx) -> Seq {
    let p = ProcPush {
        procedure: "nightly".into(),
        run: RunId(3),
        status: "failed".into(),
        title: "daffy proc nightly: failed".into(),
        body: "run 3: boom".into(),
    };
    f.db.append(&Actor::Fleetd, None, &p).unwrap()
}

fn seqs(rows: &[listing::Row]) -> Vec<Seq> {
    rows.iter().map(|r| r.seq).collect()
}

#[test]
fn a_procedure_push_is_listed_with_the_alerts_and_its_delivery_but_is_never_open() {
    let mut f = fx(&["pm"]);
    let old = alerts::raise(&mut f.db, None, "disk_low", "full").unwrap();
    f.clock.advance(Duration::from_hours(25));
    let budget = alerts::raise(&mut f.db, Some("pm"), "budget", "spent").unwrap();
    let pushed = push(&mut f);
    for _ in [old, budget] {
        let d = due(&f.db).unwrap();
        alerts::done(&mut f.db, &d).unwrap();
    }
    let d = due(&f.db).unwrap();
    assert_eq!(d.seq, pushed);
    alerts::failed(&mut f.db, &d, "notify answered 502").unwrap();
    acks::ack(&mut f.db, &[budget], &Actor::Operator, "ok").unwrap();
    assert!(acks::ack(&mut f.db, &[pushed], &Actor::Operator, "").is_err(), "a push has no ack");

    let since = Some(Timestamp(f.clock.now().as_millis() - 24 * 3_600_000));
    let recent = listing::rows(f.db.db(), Which { since, open: false, limit: 100 }).unwrap();
    assert_eq!(seqs(&recent), [budget, pushed]);
    let (a, p) = (&recent[0], &recent[1]);
    assert_eq!((a.kind(), a.delivery.state, a.is_open()), ("alert", alerts::State::Pushed, false));
    assert_eq!(a.acked.as_ref().map(|k| k.note.as_str()), Some("ok"));
    assert_eq!(
        (p.kind(), p.agent.as_deref(), p.code.as_str(), p.text.as_str()),
        ("proc_push", Some("proc:nightly"), "failed", "run 3: boom")
    );
    assert_eq!(
        (p.delivery.state, p.delivery.error.as_deref()),
        (alerts::State::Failed, Some("notify answered 502"))
    );
    let run = p.push.as_ref().map(|x| (x.procedure.as_str(), x.run, x.title.as_str()));
    assert_eq!(run, Some(("nightly", RunId(3), "daffy proc nightly: failed")));
    assert!(!p.is_open() && p.acked.is_none());

    let open = listing::rows(f.db.db(), Which { since: None, open: true, limit: 100 }).unwrap();
    assert_eq!(seqs(&open), [old], "only open alerts, of any age");
    let both = listing::rows(f.db.db(), Which { since, open: true, limit: 100 }).unwrap();
    assert_eq!(seqs(&both), [old, budget, pushed]);
    assert_eq!(both[0].delivery.state, alerts::State::Pushed);
}
