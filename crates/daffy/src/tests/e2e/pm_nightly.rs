//! A fresh `daffy-pm` sets its own nightly check: one timer at 22:00
//! local that repeats each day. Over 7 fake-clock nights each night has
//! one `timer` item and one report to the operator, and no other timer.

use daffy_core::log::EventKind;

use super::pm::{Pm, zone};

/// Nights the clock moves through.
const NIGHTS: i64 = 7;

/// The night (from 0) before which a commit lands on `main`.
const CHANGED: i64 = 3;

// spec/agents/pm.md "Tests"; spec/milestones.md M6 done-when 4.
#[test]
fn a_fresh_pm_sets_its_nightly_timer_and_reports_once_on_each_of_7_nights() {
    let mut pm = Pm::new("pm_nightly");
    let zone = zone();
    // FakeClock::START, 2026-01-01T00:00Z, is 16:00 on 2025-12-31 in the zone.
    let first = zone.parse_local("2025-12-31 22:00").unwrap();
    pm.m.send("hello");
    pm.m.settle_within(100);
    let timers = pm.timers_set();
    assert_eq!(timers.len(), 1, "the first turn set one timer: {timers:?}");
    assert_eq!(timers[0].reason, "nightly check");
    assert_eq!(timers[0].repeat.as_deref(), Some("1d"));
    assert_eq!(timers[0].fire_at, first, "the next 22:00 local");
    for night in 0..NIGHTS {
        if night == CHANGED {
            pm.land(
                "2026-01-03T10:00:00-08:00",
                "CHANGELOG.md",
                "# Changelog\n\n## [Unreleased]\n\n- agents/pm.toml, the definition of daffy-pm.\n\
                 - The git relay for agent VMs.\n",
                "feat(agentd): the git relay (daffy-1001)",
            );
        }
        pm.m.clock.set(zone.add_days(first, night));
        pm.m.settle_within(200);
    }
    let events = pm.m.events();
    let fired: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::InboxReceived(i) if i.source.family() == "timer" => Some((e.seq, i)),
            _ => None,
        })
        .collect();
    let at: Vec<_> = fired.iter().map(|(_, i)| i.sent_at).collect();
    let nights: Vec<_> = (0..NIGHTS).map(|n| zone.add_days(first, n)).collect();
    assert_eq!(at, nights, "one timer item on each night");
    assert!(fired.iter().all(|(_, i)| i.body == "nightly check"));
    let replies = pm.replies();
    for (n, (seq, _)) in fired.iter().enumerate() {
        let next = fired.get(n + 1).map(|(s, _)| *s);
        let sent = replies.iter().filter(|(r, _)| r > seq && next.is_none_or(|s| *r < s)).count();
        assert_eq!(sent, 1, "night {n} sent one report: {replies:?}");
    }
    assert_eq!(pm.timers_set().len(), 1, "no other timer_set");
    assert!(!events.iter().any(|e| e.kind.name() == "timer_cancelled"), "no timer_cancelled");
    pm.m.finish();
}
