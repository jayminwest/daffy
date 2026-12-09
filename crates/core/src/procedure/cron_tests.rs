use super::{check, next_fire};
use crate::Timestamp;

fn ts(text: &str) -> Timestamp {
    Timestamp(text.parse::<jiff::Timestamp>().unwrap().as_millisecond())
}

fn next(cron: &str, tz: &str, after: &str) -> Option<String> {
    next_fire(cron, tz, ts(after)).map(crate::timefmt::rfc3339)
}

#[test]
fn takes_the_usual_forms() {
    for cron in [
        "0 3 * * *",
        "*/5 * * * *",
        "0,30 9-17 * * 1-5",
        "0 0 1 1 7",
        "5-55/10 * * * *",
        "5/20 * * * *",
    ] {
        assert_eq!(check(cron), Ok(()), "{cron}");
    }
}

#[test]
fn refuses_another_count_a_number_out_of_range_names_and_bad_steps() {
    assert!(check("0 3 * *").unwrap_err().contains("4 fields"));
    assert!(check("60 * * * *").unwrap_err().contains("minute"));
    assert!(check("0 0 0 * *").unwrap_err().contains("day of month"));
    assert!(check("0 0 * JAN *").unwrap_err().contains("month"));
    assert!(check("*/0 * * * *").unwrap_err().contains("minute"));
    assert!(check("0 9-5 * * *").unwrap_err().contains("hour"));
    assert!(check("@daily").is_err());
}

#[test]
fn the_next_fire_is_strictly_after_and_on_the_minute() {
    let n = |c: &str, a: &str| next(c, "UTC", a).unwrap();
    assert_eq!(n("*/5 * * * *", "2026-01-01T00:00:00Z"), "2026-01-01T00:05:00Z");
    assert_eq!(n("*/5 * * * *", "2026-01-01T00:04:59.5Z"), "2026-01-01T00:05:00Z");
    assert_eq!(n("0 3 * * *", "2026-01-01T03:00:00Z"), "2026-01-02T03:00:00Z");
    assert_eq!(n("5-55/10 * * * *", "2026-01-01T00:16:00Z"), "2026-01-01T00:25:00Z");
    assert_eq!(n("5/20 * * * *", "2026-01-01T00:46:00Z"), "2026-01-01T01:05:00Z");
    // Thursday 2026-01-01: the next weekday 9:00 after Friday 17:00 is Monday.
    assert_eq!(n("0 9 * * 1-5", "2026-01-02T17:00:00Z"), "2026-01-05T09:00:00Z");
    assert_eq!(n("0 0 1 1 *", "2026-01-01T00:00:00Z"), "2027-01-01T00:00:00Z");
    assert_eq!(n("0 0 29 2 *", "2026-01-01T00:00:00Z"), "2028-02-29T00:00:00Z");
    // 7 is Sunday, as 0.
    assert_eq!(n("0 0 * * 7", "2026-01-01T00:00:00Z"), "2026-01-04T00:00:00Z");
}

#[test]
fn both_day_fields_restricted_match_either_and_a_star_step_does_not_count() {
    // The 10th, or any Monday: Monday the 5th comes first.
    assert_eq!(next("0 0 10 * 1", "UTC", "2026-01-01T00:00:00Z").unwrap(), "2026-01-05T00:00:00Z");
    // A day of week of */2 starts with *: only the day of month counts.
    assert_eq!(
        next("0 0 10 * */2", "UTC", "2026-01-01T00:00:00Z").unwrap(),
        "2026-01-10T00:00:00Z"
    );
}

#[test]
fn the_zone_moves_the_fire_and_dst_skips_and_repeats_fire_once() {
    // 3:00 in Los Angeles is 11:00 UTC in winter, 10:00 in summer.
    assert_eq!(
        next("0 3 * * *", "America/Los_Angeles", "2026-01-01T00:00:00Z").unwrap(),
        "2026-01-01T11:00:00Z"
    );
    assert_eq!(
        next("0 3 * * *", "America/Los_Angeles", "2026-07-01T00:00:00Z").unwrap(),
        "2026-07-01T10:00:00Z"
    );
    // 2026-03-08 2:30 does not exist there: it fires at 3:30 PDT.
    assert_eq!(
        next("30 2 * * *", "America/Los_Angeles", "2026-03-08T08:00:00Z").unwrap(),
        "2026-03-08T10:30:00Z"
    );
    // 2026-11-01 1:30 happens twice: one fire, then the next day.
    let first = next("30 1 * * *", "America/Los_Angeles", "2026-11-01T07:00:00Z").unwrap();
    assert_eq!(first, "2026-11-01T08:30:00Z");
    assert_eq!(next("30 1 * * *", "America/Los_Angeles", &first).unwrap(), "2026-11-02T09:30:00Z");
}

#[test]
fn a_cron_that_never_matches_or_a_bad_zone_has_no_fire() {
    assert_eq!(next("0 0 31 2 *", "UTC", "2026-01-01T00:00:00Z"), None);
    assert_eq!(next("0 0 * * *", "Mars/Olympus", "2026-01-01T00:00:00Z"), None);
}
