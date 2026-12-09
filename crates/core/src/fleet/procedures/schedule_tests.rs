//! The schedule trigger: on time, missed (fleetd down, the kill switch),
//! `catch_up`, disabled procedures and saves that change an entry.

use std::sync::Arc;

use super::*;
use crate::fleet::procedures::{Rules, add, save, set_enabled};
use crate::fleet::{BASE, DB, definitions};
use crate::procedure::runs;
use crate::slack::tables as slack;
use crate::{Clock, FakeClock, Seq};

fn ts(text: &str) -> Timestamp {
    Timestamp(format!("2026-01-01T{text}Z").parse::<jiff::Timestamp>().unwrap().as_millisecond())
}

fn text(extra: &str) -> String {
    format!(
        "export const meta = {{ name: \"nightly\", {extra} }};\n\
         export default async function (input) {{ return 1; }}\n"
    )
}

fn schedule(cron: &str, catch_up: bool) -> String {
    format!("trigger: {{ schedule: [{{ cron: \"{cron}\", catch_up: {catch_up} }}] }}")
}

/// What a look owes: the run and the missed row.
type Owed = (Option<Timestamp>, Option<(Timestamp, u32)>);

struct T {
    db: FleetDb,
    clock: Arc<FakeClock>,
}

impl T {
    /// `nightly` with `extra`, saved at 00:00, and a first look at 00:00:30.
    fn new(extra: &str) -> (Self, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::new(ts("00:00:00")));
        let c: Arc<dyn Clock> = clock.clone();
        let mut db = FleetDb::open(&dir.path().join(DB), c).unwrap();
        db.migrate(&[
            BASE,
            definitions::SCHEMA,
            super::super::SCHEMA,
            runs::SCHEMA,
            slack::SCHEMA,
            SCHEMA,
        ])
        .unwrap();
        add(&mut db, "nightly", &text(extra), &Actor::Operator, "", &Rules::default()).unwrap();
        let mut t = Self { db, clock };
        assert_eq!(t.tick("00:00:30"), []);
        (t, dir)
    }

    /// A look at `at`, each due entry marked: the runs and missed rows.
    fn tick(&mut self, at: &str) -> Vec<Owed> {
        self.clock.set(ts(at));
        let now = self.clock.now();
        let due = due(self.db.db(), now).unwrap();
        for d in &due {
            mark(&mut self.db, d).unwrap();
        }
        due.into_iter()
            .filter(|d| d.run.is_some() || d.missed.is_some())
            .map(|d| (d.run, d.missed))
            .collect()
    }

    fn save(&mut self, at: &str, extra: &str) {
        self.clock.set(ts(at));
        save(&mut self.db, "nightly", &text(extra), &Actor::Operator, "", &Rules::default())
            .unwrap();
    }

    fn missed_rows(&self) -> Vec<ScheduleMissed> {
        let events = self.db.events(Seq(0), 1000).unwrap();
        events.iter().filter_map(|e| e.payload::<ScheduleMissed>().unwrap()).collect()
    }
}

#[test]
fn the_schema_only_adds() {
    assert_eq!(SCHEMA.non_additive(), None);
}

#[test]
fn a_fire_runs_once_on_time_and_its_input_names_the_fire() {
    let (mut t, _dir) = T::new(&schedule("*/5 * * * *", false));
    assert_eq!(t.tick("00:04:59"), []);
    assert_eq!(t.tick("00:05:20"), [(Some(ts("00:05:00")), None)]);
    assert_eq!(t.tick("00:05:40"), []);
    assert_eq!(t.tick("00:10:01"), [(Some(ts("00:10:00")), None)]);
    let entry = Schedule { cron: "*/5 * * * *".into(), tz: "UTC".into(), catch_up: false };
    assert_eq!(
        schedule_input(&entry, ts("00:10:00")),
        json!({ "trigger": { "kind": "schedule", "cron": "*/5 * * * *", "at": "2026-01-01T00:10:00Z" } })
    );
}

#[test]
fn given_fleetd_down_20_minutes_then_one_missed_row_of_4_or_with_catch_up_one_run() {
    let (mut t, _dir) = T::new(&schedule("*/5 * * * *", false));
    assert_eq!(t.tick("00:02:00"), []);
    assert_eq!(t.tick("00:22:00"), [(None, Some((ts("00:20:00"), 4)))]);
    let row = ScheduleMissed { procedure: "nightly".into(), at: ts("00:20:00"), count: 4 };
    assert_eq!(t.missed_rows(), [row]);
    assert_eq!(t.tick("00:22:30"), []);

    let (mut t, _dir) = T::new(&schedule("*/5 * * * *", true));
    assert_eq!(t.tick("00:02:00"), []);
    assert_eq!(t.tick("00:22:00"), [(Some(ts("00:20:00")), None)]);
    assert_eq!(t.missed_rows(), []);
}

#[test]
fn a_fire_just_after_fleetd_comes_back_still_runs_beside_the_missed_ones() {
    let (mut t, _dir) = T::new(&schedule("*/5 * * * *", false));
    assert_eq!(t.tick("00:20:30"), [(Some(ts("00:20:00")), Some((ts("00:15:00"), 3)))]);
}

#[test]
fn fires_under_the_kill_switch_are_missed_and_counted_once_it_is_cleared() {
    let (mut t, _dir) = T::new(&schedule("*/5 * * * *", false));
    t.db.db().execute("UPDATE fleet_state SET kill_switch = 1", []).unwrap();
    assert_eq!(t.tick("00:06:00"), []);
    assert_eq!(t.tick("00:11:00"), []);
    t.db.db().execute("UPDATE fleet_state SET kill_switch = 0", []).unwrap();
    assert_eq!(t.tick("00:12:00"), [(None, Some((ts("00:10:00"), 2)))]);
}

#[test]
fn a_disabled_procedures_fires_pass_and_enabling_it_starts_no_burst() {
    let (mut t, _dir) = T::new(&schedule("*/5 * * * *", true));
    set_enabled(&mut t.db, "nightly", false, &Actor::Operator).unwrap();
    assert_eq!(t.tick("00:05:10"), []);
    assert_eq!(t.tick("00:13:00"), []);
    set_enabled(&mut t.db, "nightly", true, &Actor::Operator).unwrap();
    assert_eq!(t.tick("00:14:00"), []);
    assert_eq!(t.tick("00:15:05"), [(Some(ts("00:15:00")), None)]);
    assert_eq!(t.missed_rows(), []);
}

#[test]
fn a_save_that_changes_the_schedule_starts_it_at_the_save_and_another_save_does_not() {
    let (mut t, _dir) = T::new(&schedule("*/5 * * * *", false));
    t.save("00:13:00", &schedule("*/10 * * * *", false));
    assert_eq!(t.tick("00:13:30"), []);
    assert_eq!(t.tick("00:20:10"), [(Some(ts("00:20:00")), None)]);

    let (mut t, _dir) = T::new(&schedule("*/5 * * * *", false));
    t.save("00:13:00", &format!("description: \"two\", {}", schedule("*/5 * * * *", false)));
    assert_eq!(t.tick("00:13:30"), [(None, Some((ts("00:10:00"), 2)))]);
}

#[test]
fn an_entry_in_another_zone_fires_at_its_local_time() {
    let extra = "trigger: { schedule: [{ cron: \"0 17 * * *\", tz: \"Asia/Tokyo\" }] }";
    let (mut t, _dir) = T::new(extra);
    // 17:00 in Tokyo is 08:00 UTC.
    assert_eq!(t.tick("07:59:00"), []);
    assert_eq!(t.tick("08:00:30"), [(Some(ts("08:00:00")), None)]);
}
