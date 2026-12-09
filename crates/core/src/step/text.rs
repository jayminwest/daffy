//! Outcome texts (`core/context.md`, rule 3): the `ToolOutput.text` of each
//! outcome that is not the tool's own output. Rendered once, when the step
//! completes, and stored: a later change here never changes old requests.
//! `Revoked` uses the permit text (`core/tools.md`); `Ok` and `Error` use the
//! output or the validation message.

use std::time::Duration;

use crate::Timestamp;
use crate::timefmt::{self, Zone};

/// `Blocked` by a hook.
#[must_use]
pub fn blocked_by_hook(hook: &str, reason: &str) -> String {
    format!("blocked by hook {hook}: {reason}")
}

/// `Blocked` by fleetd.
#[must_use]
pub fn blocked_by_fleetd(reason: &str) -> String {
    format!("blocked by fleetd: {reason}")
}

/// `Interrupted`: the step started at `started`, and agentd was down for
/// `down`.
#[must_use]
pub fn interrupted(started: Timestamp, down: Duration, zone: &Zone) -> String {
    format!(
        "interrupted: started {}, agentd was down {}, outcome unknown",
        timefmt::absolute(started, zone),
        timefmt::span(down)
    )
}

/// `Poisoned`: the call crashed agentd `crashes` times.
#[must_use]
pub fn poisoned(crashes: u32) -> String {
    format!("not run: this call crashed agentd {crashes} times")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FakeClock;

    #[test]
    fn each_outcome_has_its_spec_text() {
        assert_eq!(
            blocked_by_hook("no-rm", "rm is not allowed"),
            "blocked by hook no-rm: rm is not allowed"
        );
        assert_eq!(blocked_by_fleetd("kill switch"), "blocked by fleetd: kill switch");
        assert_eq!(
            interrupted(FakeClock::START, Duration::from_mins(130), &Zone::utc()),
            "interrupted: started 2026-01-01 00:00 +00:00, agentd was down 2h 10m, outcome unknown"
        );
        assert_eq!(poisoned(3), "not run: this call crashed agentd 3 times");
    }
}
