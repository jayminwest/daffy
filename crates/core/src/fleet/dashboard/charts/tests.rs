//! The chart reads on a fixture fleet: an agent with no call, a day with
//! 100 times the median, a child, calls and events outside the window.

use std::sync::Arc;

use rusqlite::params;
use serde_json::json;

use super::*;
use crate::compaction::{self, Direct};
use crate::context::tests::{Fx, def_text, registry};
use crate::fleet::FleetDb;
use crate::fleet::dashboard::fixture::{fleet_db, replica_fx};
use crate::log::payloads::{EffectPolicy, InboxItem, StepKind, StepStarted};
use crate::log::{EventKind, Source, StepLink, Store};
use crate::{Clock as _, FakeClock, Seq, definition};

/// Day 20000 is 2024-10-04; now is its noon.
pub(super) const TODAY: i64 = 20_000;

pub(super) fn at(day: i64, hour: i64) -> i64 {
    day * DAY_MS + hour * 3_600_000
}

pub(super) fn now() -> Timestamp {
    Timestamp::from_millis(at(TODAY, 12))
}

/// A `model_calls` row: `status` `None` and `refused` set is a refusal.
pub(super) fn call(
    db: &FleetDb,
    agent: &str,
    ms: i64,
    step: i64,
    status: Option<i64>,
    refused: Option<&str>,
) {
    db.db()
        .execute(
            "INSERT INTO model_calls (agent, step_id, started_at, duration_ms, model, request_hash,
               bytes, status, refused, input_tokens, output_tokens, cache_read, cache_write,
               cost_micros)
             VALUES (?1, ?2, ?3, 1500, 'm', 'h', 10, ?4, ?5, 100, 10, 1000, 50, 7)",
            params![agent, step, ms, status, refused],
        )
        .unwrap();
}

pub(super) fn event(db: &FleetDb, ms: i64, kind: &str, actor: &str, payload: &str) -> i64 {
    db.db()
        .execute(
            "INSERT INTO fleet_events (ts, kind, v, actor, agent, payload) VALUES (?1, ?2, 1, ?3, NULL, ?4)",
            params![ms, kind, actor, payload],
        )
        .unwrap();
    db.db().last_insert_rowid()
}

pub(super) fn window(n: u32) -> Window {
    Range::Days(n).window(now(), None)
}

#[test]
fn a_range_is_parsed_without_failing_and_is_a_window_of_utc_days() {
    assert_eq!(Range::parse(None), Range::Days(14));
    assert_eq!(Range::parse(Some("all")), Range::All);
    assert_eq!(Range::parse(Some("30")), Range::Days(30));
    assert_eq!(Range::parse(Some("0")), Range::Days(1));
    assert_eq!(Range::parse(Some("400")), Range::Days(MAX_DAYS));
    assert_eq!(Range::parse(Some("x")), Range::Days(14));
    assert_eq!((Range::Days(7).query(), Range::All.query()), ("7".to_owned(), "all".to_owned()));
}

#[test]
fn a_window_is_utc_days_to_today_and_all_starts_at_the_first_event() {
    let w = window(14);
    assert_eq!((w.first, w.last, w.len()), (Day(TODAY - 13), Day(TODAY), 14));
    assert_eq!((w.since(), w.until()), (at(TODAY - 13, 0), at(TODAY + 1, 0)));
    assert_eq!((w.index(Day(TODAY)), w.index(Day(TODAY - 14))), (Some(13), None));
    assert_eq!(Day(TODAY).to_string(), "2024-10-04");
    assert_eq!(Day::of(Timestamp::from_millis(at(TODAY, 24) - 1)), Day(TODAY));
    let first = Some(Timestamp::from_millis(at(TODAY - 38, 5)));
    assert_eq!(Range::All.window(now(), first).len(), 39);
    assert_eq!(Range::All.window(now(), None).len(), 1);
    let wrong = Some(Timestamp::from_millis(0));
    assert_eq!(Range::All.window(now(), wrong).len(), usize::try_from(MAX_ALL_DAYS).unwrap());
}

#[test]
fn model_days_have_a_row_a_day_also_for_an_agent_with_no_call() {
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    let mut step = 0;
    let mut steps = |n: i64, day: i64| {
        for _ in 0..n {
            step += 1;
            call(&db, "a", at(day, 3), step, Some(200), None);
        }
    };
    for day in TODAY - 13..=TODAY {
        steps(if day == TODAY - 5 { 200 } else { 2 }, day);
    }
    steps(9, TODAY - 20);
    // A retried call is one step; a refusal and a 500 are failed calls.
    call(&db, "a", at(TODAY, 4), 226, Some(200), None);
    call(&db, "a", at(TODAY, 5), 9_000, None, Some("budget"));
    call(&db, "a", at(TODAY, 6), 9_001, Some(500), None);
    call(&db, "a/c1", at(TODAY - 1, 1), 1, Some(200), None);
    call(&db, "ab", at(TODAY - 1, 1), 1, Some(200), None);

    let w = window(14);
    let a = model_days(db.db(), Some("a"), w).unwrap();
    assert_eq!(a.len(), 14);
    let steps: Vec<u64> = a.iter().map(|d| d.steps).collect();
    let mut want = vec![2; 14];
    want[8] = 200;
    want[12] = 3;
    want[13] = 4;
    assert_eq!(steps, want);
    let today = a[13];
    assert_eq!((today.calls, today.failed), (5, 2));
    assert_eq!(
        (today.input_tokens, today.output_tokens, today.cache_read, today.cache_write),
        (500, 50, 5000, 250)
    );
    assert_eq!((today.tokens(), today.cost_micros), (5800, 35));

    let b = model_days(db.db(), Some("b"), w).unwrap();
    assert_eq!(b, vec![DayUsage::default(); 14]);
    let fleet = model_days(db.db(), None, w).unwrap();
    assert_eq!(fleet[12].steps, 4);
    let all = model_days(
        db.db(),
        None,
        Range::All.window(now(), Some(Timestamp::from_millis(at(TODAY - 20, 0)))),
    )
    .unwrap();
    assert_eq!((all.len(), all[0].steps), (21, 9));
}

#[test]
fn agent_days_are_each_top_level_paths_model_days_steps_in_one_read() {
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    call(&db, "a", at(TODAY, 1), 1, Some(200), None);
    // A retry is one step; a child's step is its agent's.
    call(&db, "a", at(TODAY, 2), 1, Some(200), None);
    call(&db, "a/c1", at(TODAY, 3), 1, Some(200), None);
    call(&db, "a", at(TODAY - 3, 3), 2, Some(500), None);
    call(&db, "ab", at(TODAY - 1, 1), 1, Some(200), None);
    call(&db, "run-7/c1-1", at(TODAY, 1), 1, Some(200), None);
    call(&db, "a", at(TODAY - 20, 1), 3, Some(200), None);

    let w = window(14);
    let days = agent_days(db.db(), w).unwrap();
    let names: Vec<&str> = days.series.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["a", "ab", "run-7"]);
    for name in ["a", "ab"] {
        let one: Vec<u64> =
            model_days(db.db(), Some(name), w).unwrap().iter().map(|d| d.steps).collect();
        assert_eq!(days.get(name).unwrap().values, one, "{name}: the same steps as model_days");
    }
    assert_eq!(days.get("a").unwrap().total(), 3);
    assert!(days.get("b").is_none());
    assert!(
        agent_days(db.db(), Range::Days(1).window(Timestamp::from_millis(at(TODAY + 9, 0)), None))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn latency_is_the_last_finished_calls_of_the_path_itself_in_start_order() {
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    db.db().execute_batch("BEGIN").unwrap();
    for i in 0..510 {
        call(&db, "a", at(TODAY, 1) + i, i, Some(200), None);
    }
    db.db().execute_batch("COMMIT").unwrap();
    call(&db, "a", at(TODAY, 2), 600, None, Some("budget"));
    db.db()
        .execute("UPDATE model_calls SET duration_ms = NULL, output_tokens = NULL WHERE refused IS NOT NULL", [])
        .unwrap();
    call(&db, "a/c1", at(TODAY, 3), 1, Some(200), None);
    let pts = latency(db.db(), "a", window(14)).unwrap();
    assert_eq!(pts.len(), usize::try_from(STEPS).unwrap());
    assert_eq!((pts[0].step_id, pts.last().unwrap().step_id), (Seq(10), Seq(509)));
    assert_eq!((pts[0].duration_ms, pts[0].output_tokens, pts[0].model.as_str()), (1500, 10, "m"));
    assert_eq!(latency(db.db(), "b", window(14)).unwrap(), []);
}

#[test]
fn fleet_events_by_day_and_actor_by_kind_and_alerts_with_their_time_to_ack() {
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    event(&db, at(TODAY - 30, 0), "fleetd_started", "fleetd", "{}");
    event(&db, at(TODAY - 2, 1), "fleetd_started", "fleetd", "{}");
    event(&db, at(TODAY, 1), "command_queued", "dashboard:me@example.com", "{}");
    event(&db, at(TODAY, 2), "command_queued", "agent:pm", "{}");
    event(&db, at(TODAY, 3), "command_queued", "operator", "{}");
    let raise = |hour: i64, code: &str| {
        event(
            &db,
            at(TODAY, hour),
            "alert",
            "fleetd",
            &json!({"code": code, "text": "t"}).to_string(),
        )
    };
    let ack = |seq: i64, after_ms: i64| {
        db.db()
            .execute(
                "INSERT INTO alert_acks (alert_seq, at, by) SELECT seq, ts + ?2, 'operator' FROM fleet_events WHERE seq = ?1",
                params![seq, after_ms],
            )
            .unwrap();
    };
    let (x, y, z) = (raise(4, "budget"), raise(5, "budget"), raise(6, "channel_down"));
    raise(7, "budget");
    ack(x, 30_000);
    ack(y, 2 * 3_600_000);
    ack(z, 3 * DAY_MS);

    let w = window(14);
    let by_actor = events_days(db.db(), w).unwrap();
    let names: Vec<&str> = by_actor.series.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["agent", "dashboard", "fleetd", "operator"]);
    assert_eq!(by_actor.get("fleetd").unwrap().values[11..], [1, 0, 4]);
    assert_eq!(by_actor.get("fleetd").unwrap().total(), 5);
    assert_eq!(by_actor.totals()[13], 7);
    let kinds = events_by_kind(db.db(), w).unwrap();
    assert_eq!(
        kinds,
        [("alert".into(), 4), ("command_queued".into(), 3), ("fleetd_started".into(), 1)]
    );
    let alerts = alerts_by_kind(db.db(), w).unwrap();
    assert_eq!(alerts, [("budget".into(), 3), ("channel_down".into(), 1)]);
    let acks: Vec<(&str, u64)> =
        ack_times(db.db(), w).unwrap().iter().map(|b| (b.label, b.count)).collect();
    assert_eq!(
        acks,
        [("< 1m", 1), ("1m-10m", 0), ("10m-1h", 0), ("1h-6h", 1), ("6h-1d", 0), ("1d+", 1)]
    );
    assert_eq!(first_event(db.db()).unwrap(), Some(Timestamp::from_millis(at(TODAY - 30, 0))));
    let empty = fleet_db(tempfile::tempdir().unwrap().path());
    assert!(events_days(empty.db(), w).unwrap().is_empty());
}

pub(super) fn received(store: &mut Store, clock: &FakeClock, ms: i64, source: &str, key: &str) {
    clock.set(Timestamp::from_millis(ms));
    let item = InboxItem {
        source: Source::new(source),
        sender: None,
        sent_at: clock.now(),
        dedupe_key: key.into(),
        body: key.into(),
        meta: json!({}),
        ambient: false,
    };
    store.append(crate::log::NewEvent::new(EventKind::InboxReceived(item))).unwrap();
}

#[test]
fn inbox_items_per_day_by_source_family_of_one_replica_and_of_the_fleet() {
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    db.db()
        .execute_batch("INSERT INTO agents (name, created_at) VALUES ('a', 0), ('b', 0), ('c', 0)")
        .unwrap();
    let clock = Arc::new(FakeClock::default());
    let open = |name: &str| {
        let path = crate::replica::file(dir.path(), name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        Store::create(&path, name, clock.clone()).unwrap()
    };
    let (mut a, mut b) = (open("a"), open("b"));
    received(&mut a, &clock, at(TODAY, 1), "slack:C1", "1");
    received(&mut a, &clock, at(TODAY, 2), "slack:C2", "2");
    received(&mut a, &clock, at(TODAY - 1, 2), "cli", "3");
    received(&mut a, &clock, at(TODAY - 40, 2), "cli", "4");
    received(&mut b, &clock, at(TODAY, 3), "timer:7", "5");
    received(&mut b, &clock, at(TODAY, 4), "slack:C1", "6");

    let w = window(14);
    let one = inbox_days(a.db(), w).unwrap();
    let names: Vec<&str> = one.series.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["cli", "slack"]);
    assert_eq!((one.get("slack").unwrap().values[13], one.get("cli").unwrap().values[12]), (2, 1));
    assert_eq!(one.get("cli").unwrap().total(), 1);
    // `c` has no replica: it adds nothing.
    let fleet = fleet_inbox_days(db.db(), dir.path(), w).unwrap();
    assert_eq!(fleet.get("slack").unwrap().values[13], 3);
    assert_eq!(fleet.get("timer").unwrap().total(), 1);
    assert_eq!(fleet.totals().iter().sum::<u64>(), 5);
}

pub(super) fn model_step(fx: &mut Fx, ms: i64, bytes: u64) -> Seq {
    fx.clock.set(Timestamp::from_millis(ms));
    let started = StepStarted {
        kind: StepKind::Model,
        input: json!({"model": "m", "request_hash": "h", "bytes": bytes}),
        policy: EffectPolicy::Rerun,
        attempt: 1,
    };
    fx.append(EventKind::StepStarted(started), StepLink::This)
}

#[test]
fn request_bytes_are_the_model_steps_of_the_window_with_their_compactions() {
    let mut fx = replica_fx();
    model_step(&mut fx, at(TODAY - 20, 1), 1);
    let first = model_step(&mut fx, at(TODAY - 2, 1), 1000);
    model_step(&mut fx, at(TODAY - 2, 2), 2000);
    let prefix =
        compaction::prefix(&fx.def, &definition::version(&def_text("")), &registry(&fx.def), None);
    let emergency = Direct::Emergency { handoff: "h".into() };
    compaction::run_direct(&mut fx.store, emergency, prefix, &mut std::io::sink()).unwrap();
    let last = model_step(&mut fx, at(TODAY, 1), 500);

    let r = request_bytes(fx.store.db(), window(14)).unwrap();
    let pts: Vec<(Seq, u64)> = r.steps.iter().map(|s| (s.step_id, s.bytes)).collect();
    assert_eq!(pts[0], (first, 1000));
    assert_eq!(pts.last(), Some(&(last, 500)));
    assert_eq!(pts.len(), 3);
    assert_eq!(r.compactions.len(), 1);
    assert!(r.compactions[0].0 > first && r.compactions[0].0 < last);
    let none = request_bytes(
        fx.store.db(),
        Range::Days(1).window(Timestamp::from_millis(at(TODAY + 5, 0)), None),
    );
    assert_eq!(none.unwrap(), RequestBytes::default());
    assert_eq!(model_steps(fx.store.db()).unwrap(), 4, "every model step, in no window");
}
