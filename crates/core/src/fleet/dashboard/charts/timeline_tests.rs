//! The timeline reads on a real replica and `fleet.db`: working spans,
//! pauses, agentd down, marks, the kill switch, an agent with no replica.

use std::sync::Arc;

use serde_json::json;

use super::tests::{TODAY, at, event, now, window};
use super::*;
use crate::context::tests::Fx;
use crate::fleet::dashboard::fixture::{fleet_db, replica_fx};
use crate::log::payloads::{
    AgentPaused, AgentResumed, AgentdStarted, EffectPolicy, Outcome, PauseBy, StepCompleted,
    StepKind, StepOutput, StepStarted,
};
use crate::log::{EventKind, StepLink, Store};
use crate::{FakeClock, Seq};

/// A model step from `ms` to `ms + len`; `None`: in flight.
fn model(fx: &mut Fx, ms: i64, len: Option<i64>) -> Seq {
    fx.clock.set(Timestamp::from_millis(ms));
    let s = StepStarted {
        kind: StepKind::Model,
        input: json!({"model": "m", "request_hash": "h", "bytes": 1}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    let id = fx.append(EventKind::StepStarted(s), StepLink::This);
    if let Some(len) = len {
        fx.clock.set(Timestamp::from_millis(ms + len));
        let done = StepCompleted {
            outcome: Outcome::Error,
            output: StepOutput::Failed { error: "e".into() },
            duration_ms: 1,
            verified: false,
        };
        fx.append(EventKind::StepCompleted(done), StepLink::Of(id));
    }
    id
}

fn at_kind(fx: &mut Fx, ms: i64, kind: EventKind) -> Seq {
    fx.clock.set(Timestamp::from_millis(ms));
    fx.append(kind, StepLink::None)
}

fn paused() -> EventKind {
    EventKind::AgentPaused(AgentPaused { by: PauseBy::Operator, reason: "r".into() })
}

fn resumed() -> EventKind {
    EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator })
}

fn started(down_ms: u64) -> EventKind {
    let s = AgentdStarted {
        binary: "b".into(),
        definition: "1".into(),
        down_ms,
        in_flight: 0,
        poisoned: 0,
    };
    EventKind::AgentdStarted(s)
}

fn seq(m: &Mark) -> i64 {
    i64::try_from(m.seq.0).unwrap()
}

fn ms(s: &Span) -> (i64, i64) {
    (s.start.as_millis(), s.end.as_millis())
}

#[test]
fn a_replica_has_working_spans_pauses_downs_and_marks_in_the_window() {
    let mut fx = replica_fx();
    let t = at(TODAY, 1);
    at_kind(&mut fx, at(TODAY - 20, 0), paused());
    model(&mut fx, t, Some(30_000));
    model(&mut fx, t + 30_000 + GAP_MS, Some(10_000));
    model(&mut fx, t + 30_000 + GAP_MS + 10_000 + GAP_MS + 1, Some(5_000));
    at_kind(&mut fx, at(TODAY, 2), resumed());
    let start = at_kind(&mut fx, at(TODAY, 3), started(60_000));
    at_kind(&mut fx, at(TODAY, 4), paused());
    model(&mut fx, at(TODAY, 5), None);

    let l = lanes(fx.store.db(), window(14), now()).unwrap();
    let second = t + 30_000 + GAP_MS + 10_000 + GAP_MS + 1;
    assert_eq!(
        l.working.iter().map(ms).collect::<Vec<_>>(),
        [(t, t + 30_000 + GAP_MS + 10_000), (second, second + 5_000), (at(TODAY, 5), at(TODAY, 5))]
    );
    // The pause from before the window starts at its first day.
    assert_eq!(
        l.paused.iter().map(ms).collect::<Vec<_>>(),
        [(at(TODAY - 13, 0), at(TODAY, 2)), (at(TODAY, 4), at(TODAY, 12))]
    );
    assert_eq!(l.down.iter().map(ms).collect::<Vec<_>>(), [(at(TODAY, 3) - 60_000, at(TODAY, 3))]);
    assert_eq!(l.down[0].ms(), 60_000);
    let marks: Vec<(&str, Seq)> = l.marks.iter().map(|m| (m.kind.as_str(), m.seq)).collect();
    assert_eq!(marks, [("agentd_started", start)]);
    let later = lanes(
        fx.store.db(),
        Range::Days(1).window(Timestamp::from_millis(at(TODAY + 9, 1)), None),
        Timestamp::from_millis(at(TODAY + 9, 1)),
    )
    .unwrap();
    assert_eq!((later.working.len(), later.paused.len()), (0, 1));
}

#[test]
fn fleetd_has_the_kill_switch_and_marks_and_every_agent_with_a_replica_a_lane() {
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    event(&db, at(TODAY - 20, 0), "kill_switch_set", "operator", "{}");
    event(&db, at(TODAY, 1), "kill_switch_cleared", "operator", "{}");
    let start = event(&db, at(TODAY, 2), "fleetd_started", "fleetd", "{}");
    let alert = event(&db, at(TODAY, 3), "alert", "fleetd", r#"{"code": "budget", "text": "t"}"#);
    event(&db, at(TODAY, 4), "kill_switch_set", "operator", "{}");
    db.db()
        .execute_batch("INSERT INTO agents (name, created_at) VALUES ('a', 0), ('b', 0)")
        .unwrap();
    let clock = Arc::new(FakeClock::default());
    let path = crate::replica::file(dir.path(), "a");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut a = Store::create(&path, "a", clock.clone()).unwrap();
    a.add_projection(Box::new(crate::step::StepsTable));
    clock.set(Timestamp::from_millis(at(TODAY, 6)));
    a.append(crate::log::NewEvent::new(paused())).unwrap();

    let f = fleetd_lane(db.db(), window(14), now()).unwrap();
    assert_eq!(
        f.kill_switch.iter().map(ms).collect::<Vec<_>>(),
        [(at(TODAY - 13, 0), at(TODAY, 1)), (at(TODAY, 4), at(TODAY, 12))]
    );
    let marks: Vec<(&str, i64)> = f.marks.iter().map(|m| (m.kind.as_str(), seq(m))).collect();
    assert_eq!(marks, [("fleetd_started", start), ("alert", alert)]);
    let all = fleet_timeline(db.db(), dir.path(), window(14), now()).unwrap();
    assert_eq!(all.agents.len(), 1);
    assert_eq!(all.agents[0].0, "a");
    assert_eq!(
        all.agents[0].1.paused.iter().map(ms).collect::<Vec<_>>(),
        [(at(TODAY, 6), at(TODAY, 12))]
    );
    assert_eq!(all.fleetd, f);
}
