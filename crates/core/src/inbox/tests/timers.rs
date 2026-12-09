//! Timers: set, cancel, `fire_due`, `next_fire`, repeat and late.

use super::*;
use crate::inbox::{
    Cancel, InboxError, TimerStatus, cancel_timer, next_fire, next_occurrence, set_timer,
    should_wake, timers,
};
use crate::log::payloads::TimerSet;
use crate::timefmt::{Zone, absolute};

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;

fn set(fx: &mut Fx, fire_at: Timestamp, repeat: Option<&str>, reason: &str) -> Seq {
    let step = fx.step();
    let t = TimerSet { fire_at, repeat: repeat.map(str::to_owned), reason: reason.into() };
    set_timer(&mut fx.store, step, t).unwrap()
}

fn at(base: Timestamp, ms: i64) -> Timestamp {
    Timestamp(base.as_millis() + ms)
}

#[test]
fn given_a_timer_two_minutes_out_when_two_minutes_pass_then_one_timer_item_exists_and_the_agent_wakes()
 {
    let mut fx = Fx::new();
    let fire = at(fx.now(), 2 * MIN);
    let timer = set(&mut fx, fire, None, "check the build");
    assert_eq!(next_fire(&fx.store).unwrap(), Some(fire));
    fx.advance(Duration::from_secs(119));
    assert_eq!(fx.fire_due(), vec![]);
    fx.advance(Duration::from_secs(1));
    let items = fx.fire_due();
    assert_eq!(items.len(), 1);
    assert_eq!(fx.fire_due(), vec![]);
    assert_eq!(fx.count("inbox_received"), 1);
    assert!(should_wake(&fx.store, None, crate::Timestamp(0)).unwrap());
    let item = fx.item(items[0]);
    assert_eq!((item.source.as_str(), item.body.as_str()), ("timer", "check the build"));
    assert_eq!(item.dedupe_key, format!("timer:{timer}:{}", fire.as_millis()));
    assert_eq!(item.meta["timer"], timer.get());
    assert_eq!(next_fire(&fx.store).unwrap(), None);
    let text = fx.deliver().unwrap().text;
    assert!(text.contains("source=\"timer\" sent=\"2026-01-01 00:02 +00:00 (&lt;1m ago)\" set=\"2026-01-01 00:00 +00:00 (2m ago)\">"), "{text}");
    assert!(!text.contains("late="), "{text}");
}

#[test]
fn given_a_set_timer_step_that_reruns_after_a_kill_then_one_timer_exists() {
    let mut fx = Fx::new();
    let step = fx.step();
    let t = TimerSet { fire_at: at(fx.now(), HOUR), repeat: None, reason: "r".into() };
    let first = set_timer(&mut fx.store, step, t.clone()).unwrap();
    let rerun = set_timer(&mut fx.store, step, TimerSet { reason: "other".into(), ..t }).unwrap();
    assert_eq!(first, rerun);
    assert_eq!(fx.count("timer_set"), 1);
    assert_eq!(timers(&fx.store).unwrap().len(), 1);
}

#[test]
fn given_agentd_down_from_0100_to_0300_and_a_timer_for_0200_then_one_item_shows_it_fired_1h_late() {
    let mut fx = Fx::new();
    let base = fx.now();
    fx.clock.set(at(base, HOUR));
    set(&mut fx, at(base, 2 * HOUR), None, "two o'clock");
    // Down: nothing runs until 03:00. Startup opens a new inbox.
    fx.clock.set(at(base, 3 * HOUR));
    fx.inbox = Inbox::new(Outputs::new(fx.dir.path()));
    let now = fx.now();
    let err = fx.inbox.fire_due(&mut fx.store, &fx.def, &fx.hooks, now).unwrap_err();
    assert!(matches!(err, InboxError::NotOpen { what: "fire_due" }), "{err}");
    fx.inbox.open();
    assert_eq!(fx.fire_due().len(), 1);
    assert_eq!(fx.fire_due().len(), 0);
    let text = fx.deliver().unwrap().text;
    assert!(text.contains("sent=\"2026-01-01 02:00 +00:00 (1h ago)\""), "{text}");
    assert!(text.contains(" late=\"1h\">"), "{text}");
}

#[test]
fn given_a_repeating_1d_timer_and_3_days_down_when_agentd_starts_then_one_item_fires_and_next_fire_at_is_after_now()
 {
    let mut fx = Fx::new();
    let first = at(fx.now(), HOUR);
    let timer = set(&mut fx, first, Some("1d"), "nightly");
    fx.clock.set(at(first, 3 * 24 * HOUR + 30 * MIN));
    assert_eq!(fx.fire_due().len(), 1);
    assert_eq!(fx.fire_due().len(), 0);
    let row = timers(&fx.store).unwrap().pop().unwrap();
    assert_eq!((row.seq, row.status), (timer, TimerStatus::Pending));
    assert!(row.fire_at > fx.now());
    assert_eq!(row.fire_at, at(first, 4 * 24 * HOUR));
    // The next day fires again, as a new item.
    fx.clock.set(row.fire_at);
    assert_eq!(fx.fire_due().len(), 1);
    assert_eq!(fx.count("inbox_received"), 2);
    assert!(fx.store.projections_match_rebuild().unwrap());
}

#[test]
fn given_a_paused_agent_and_a_timer_due_then_the_item_is_logged_at_fire_time_and_delivered_after_resume()
 {
    let mut fx = Fx::new();
    let fire = at(fx.now(), 10 * MIN);
    set(&mut fx, fire, None, "while paused");
    fx.clock.set(fire);
    // Paused: the loop fires timers on its tick but does not call the model.
    let item = fx.fire_due()[0];
    let ts = fx.events().into_iter().find(|e| e.seq == item).unwrap().ts;
    assert_eq!(ts, fire);
    fx.advance(Duration::from_hours(1));
    // Resumed.
    assert_eq!(fx.deliver_commit().unwrap().items, vec![item]);
}

#[test]
fn cancel_timer_cancels_once_then_reports_the_status_and_an_unknown_id_lists_the_pending() {
    let mut fx = Fx::new();
    let now = fx.now();
    let keep = set(&mut fx, at(now, HOUR), None, "keep");
    let gone = set(&mut fx, at(now, 2 * HOUR), None, "gone");
    assert_eq!(cancel_timer(&mut fx.store, gone, "no need").unwrap(), Cancel::Cancelled);
    assert_eq!(
        cancel_timer(&mut fx.store, gone, "again").unwrap(),
        Cancel::Already(TimerStatus::Cancelled)
    );
    assert_eq!(fx.count("timer_cancelled"), 1);
    let err = cancel_timer(&mut fx.store, Seq(999), "x").unwrap_err();
    assert_eq!(err.to_string(), format!("timer 999 does not exist. Pending timers: {keep}"));
    assert_eq!(err.code(), "not_found");
    fx.clock.set(at(fx.now(), 3 * HOUR));
    assert_eq!(fx.fire_due().len(), 1);
    assert_eq!(
        cancel_timer(&mut fx.store, keep, "late").unwrap(),
        Cancel::Already(TimerStatus::Fired)
    );
    let err = cancel_timer(&mut fx.store, Seq(999), "x").unwrap_err();
    assert!(err.to_string().ends_with("Pending timers: none"), "{err}");
}

#[test]
fn a_repeat_in_whole_days_keeps_the_local_time_across_dst_and_other_repeats_use_elapsed_time() {
    let la = Zone::named("America/Los_Angeles").unwrap();
    // Spring forward: 02:00 does not exist on 2026-03-08.
    let anchor = la.parse_local("2026-03-07 02:00").unwrap();
    let day = Duration::from_hours(24);
    let after = |t: &str| next_occurrence(anchor, day, la.parse_local(t).unwrap(), &la);
    assert_eq!(absolute(after("2026-03-07 02:00"), &la), "2026-03-08 03:00 -07:00");
    assert_eq!(absolute(after("2026-03-08 03:00"), &la), "2026-03-09 02:00 -07:00");
    assert_eq!(absolute(after("2026-03-20 12:00"), &la), "2026-03-21 02:00 -07:00");
    let two = next_occurrence(anchor, Duration::from_hours(48), anchor, &la);
    assert_eq!(absolute(two, &la), "2026-03-09 02:00 -07:00");
    let hourly = next_occurrence(anchor, Duration::from_mins(90), at(anchor, 4 * HOUR), &la);
    assert_eq!(hourly, at(anchor, 270 * MIN));
}
