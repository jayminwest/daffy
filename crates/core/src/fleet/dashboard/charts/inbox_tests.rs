//! The inbox chart reads on real replicas: waiting by age, wake
//! decisions with their delays, arrivals by weekday and hour.

use std::sync::Arc;

use super::tests::{TODAY, at, now, received, window};
use super::*;
use crate::fleet::dashboard::fixture::fleet_db;
use crate::log::payloads::{InboxDelivered, WakeDecided, WakeVerdict};
use crate::log::{EventKind, NewEvent, Store};
use crate::{FakeClock, Seq};

fn open(dir: &Path, name: &str, clock: &Arc<FakeClock>) -> Store {
    let path = crate::replica::file(dir, name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    Store::create(&path, name, clock.clone()).unwrap()
}

/// The seq of the item received last.
fn last(store: &Store) -> Seq {
    let seq: i64 =
        store.db().query_row("SELECT MAX(item_seq) FROM inbox", [], |r| r.get(0)).unwrap();
    Seq(u64::try_from(seq).unwrap())
}

fn decide(store: &mut Store, clock: &FakeClock, ms: i64, item: Seq, verdict: WakeVerdict) {
    clock.set(Timestamp::from_millis(ms));
    let w = WakeDecided { item, verdict, reason: "r".into() };
    store.append(NewEvent::new(EventKind::WakeDecided(w))).unwrap();
}

fn deliver(store: &mut Store, clock: &FakeClock, ms: i64, items: Vec<Seq>) {
    clock.set(Timestamp::from_millis(ms));
    let d = InboxDelivered { items, now: clock_now(clock), more: 0, text: "e".into() };
    store.append(NewEvent::new(EventKind::InboxDelivered(d))).unwrap();
}

fn clock_now(clock: &FakeClock) -> Timestamp {
    use crate::Clock as _;
    clock.now()
}

#[test]
fn waiting_items_are_counted_by_age_and_state_now_also_over_the_fleet() {
    let dir = tempfile::tempdir().unwrap();
    let db = fleet_db(dir.path());
    db.db()
        .execute_batch("INSERT INTO agents (name, created_at) VALUES ('a', 0), ('b', 0), ('c', 0)")
        .unwrap();
    let clock = Arc::new(FakeClock::default());
    let (mut a, mut b) = (open(dir.path(), "a", &clock), open(dir.path(), "b", &clock));
    let noon = at(TODAY, 12);
    received(&mut a, &clock, noon - 30_000, "cli", "1");
    received(&mut a, &clock, noon - 2 * 3_600_000, "cli", "2");
    let old = last(&a);
    decide(&mut a, &clock, noon - 3_600_000, old, WakeVerdict::Defer);
    received(&mut a, &clock, noon - 3 * DAY_MS, "slack:C1", "3");
    received(&mut a, &clock, noon - 5 * 60_000, "cli", "4");
    let done = last(&a);
    deliver(&mut a, &clock, noon - 4 * 60_000, vec![done]);
    received(&mut b, &clock, noon - 20 * 60_000, "timer:1", "5");

    let one = waiting_by_age(a.db(), now()).unwrap();
    let got: Vec<(&str, u64, u64)> = one.iter().map(|x| (x.label, x.pending, x.deferred)).collect();
    assert_eq!(
        got,
        [
            ("< 1m", 1, 0),
            ("1m-10m", 0, 0),
            ("10m-1h", 0, 0),
            ("1h-6h", 0, 1),
            ("6h-1d", 0, 0),
            ("1d+", 1, 0)
        ]
    );
    // `c` has no replica.
    let fleet = fleet_waiting_by_age(db.db(), dir.path(), now()).unwrap();
    assert_eq!((fleet[2].pending, fleet[0].pending, fleet[3].deferred), (1, 1, 1));
    let empty = open(dir.path(), "c", &clock);
    assert!(waiting_by_age(empty.db(), now()).unwrap().iter().all(|x| x.pending + x.deferred == 0));
}

#[test]
fn wake_decisions_count_each_verdict_and_bucket_the_delay_to_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let mut a = open(dir.path(), "a", &clock);
    let t = at(TODAY - 100, 1);
    let mut items = Vec::new();
    for (i, delay) in [(1, 2_000), (2, 30_000), (3, 2 * DAY_MS)] {
        received(&mut a, &clock, t, "cli", &i.to_string());
        let item = last(&a);
        decide(&mut a, &clock, t + 1, item, WakeVerdict::Wake);
        items.push((item, delay));
    }
    for (item, delay) in items {
        deliver(&mut a, &clock, t + delay, vec![item]);
    }
    received(&mut a, &clock, t, "cli", "4");
    let deferred = last(&a);
    decide(&mut a, &clock, t + 1, deferred, WakeVerdict::Defer);
    received(&mut a, &clock, t, "cli", "5");
    let dropped = last(&a);
    decide(&mut a, &clock, t + 1, dropped, WakeVerdict::Drop);

    let w = wake_decisions(a.db()).unwrap();
    assert_eq!((w.wake, w.defer, w.drop), (3, 1, 1));
    let delays: Vec<(&str, u64)> = w.delays.iter().map(|b| (b.label, b.count)).collect();
    assert_eq!(
        delays,
        [("< 10s", 1), ("10s-1m", 1), ("1m-10m", 0), ("10m-1h", 0), ("1h-1d", 0), ("1d+", 1)]
    );
}

#[test]
fn arrivals_are_by_utc_weekday_and_hour_in_the_window() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let mut a = open(dir.path(), "a", &clock);
    // TODAY, 2024-10-04, is a Friday; the day before a Thursday.
    received(&mut a, &clock, at(TODAY, 9) + 5, "cli", "1");
    received(&mut a, &clock, at(TODAY, 9) + 9, "cli", "2");
    received(&mut a, &clock, at(TODAY - 1, 23), "cli", "3");
    received(&mut a, &clock, at(TODAY - 3, 0), "cli", "4");
    received(&mut a, &clock, at(TODAY - 30, 9), "cli", "5");
    let grid = arrivals(a.db(), window(14)).unwrap();
    assert_eq!((grid[4][9], grid[3][23], grid[1][0]), (2, 1, 1));
    assert_eq!(grid.iter().flatten().sum::<u64>(), 4);
}
