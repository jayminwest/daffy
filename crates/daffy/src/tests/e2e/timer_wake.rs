//! A timer that the agent sets wakes it when idle, with the timer item in the envelope.

use std::time::Duration;

use super::Scenario;

// spec/milestones.md M0 done-when 2.
#[test]
fn a_timer_for_2_minutes_wakes_the_idle_agent_with_the_timer_item() {
    let mut m = Scenario::new("timer_wake", "");
    m.send("Set a timer for 2 minutes with the reason 'check the oven'. Then end your turn.");
    m.settle();
    let timers = m.events().iter().filter(|e| e.kind.name() == "timer_set").count();
    assert_eq!(timers, 1, "the model set one timer");
    let before = m.envelopes().len();
    assert_eq!(m.settle(), Vec::<&str>::new(), "idle until the timer fires");
    m.clock.advance(Duration::from_secs(120));
    let did = m.settle();
    assert_eq!(did.first(), Some(&"call_model"), "{did:?}");
    let envelopes = m.envelopes();
    let woke = &envelopes[before];
    assert!(woke.contains("source=\"timer"), "{woke}");
    assert!(woke.contains("check the oven"), "{woke}");
    m.finish();
}
