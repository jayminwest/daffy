//! [`Downtime`]: the `channel_down` alert (`core/channels.md`, "Failures").
//! The adapter restarts its inbound side with backoff; after
//! `channels.down_alert` down, agentd raises `channel_down` once per outage.

use std::time::Duration;

use crate::Timestamp;
use crate::log::payloads::AlertRaised;

/// The state of one channel's inbound side.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Downtime {
    since: Option<Timestamp>,
    error: String,
    alerted: bool,
}

impl Downtime {
    /// The inbound side failed at `now` with `error`. A failure while it is
    /// already down keeps the first time and takes the newest error.
    pub fn down(&mut self, now: Timestamp, error: &str) {
        self.since.get_or_insert(now);
        error.clone_into(&mut self.error);
    }

    /// The inbound side runs again: the outage ends.
    pub fn up(&mut self) {
        *self = Self::default();
    }

    /// Since when the inbound side is down, if it is.
    #[must_use]
    pub fn since(&self) -> Option<Timestamp> {
        self.since
    }

    /// The `channel_down` alert of `family`, when the side is down for at
    /// least `down_alert` at `now` and this outage has no alert yet. The
    /// caller raises it ([`Store::raise`](crate::log::Store::raise)).
    pub fn check(
        &mut self,
        family: &str,
        now: Timestamp,
        down_alert: Duration,
    ) -> Option<AlertRaised> {
        let since = self.since?;
        if self.alerted || now.saturating_since(since) < down_alert {
            return None;
        }
        self.alerted = true;
        Some(AlertRaised::channel_down(family, since, &self.error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::payloads::AlertCode;

    const FIVE_MIN: Duration = Duration::from_secs(300);

    fn at(secs: i64) -> Timestamp {
        Timestamp(secs * 1_000)
    }

    #[test]
    fn alerts_once_after_down_alert_and_again_after_a_new_outage() {
        let mut d = Downtime::default();
        assert_eq!(d.check("slack", at(0), FIVE_MIN), None);
        d.down(at(10), "connect: refused");
        d.down(at(100), "401");
        assert_eq!(d.since(), Some(at(10)));
        assert_eq!(d.check("slack", at(309), FIVE_MIN), None);
        let alert = d.check("slack", at(310), FIVE_MIN).unwrap();
        assert_eq!(alert.code, AlertCode::ChannelDown);
        assert!(alert.text.starts_with("channel slack is down since 1970-01-01T00:00:10Z"));
        assert!(alert.text.ends_with(": 401"), "{}", alert.text);
        assert_eq!(d.check("slack", at(900), FIVE_MIN), None);
        d.up();
        assert_eq!(d.since(), None);
        d.down(at(1000), "timeout");
        assert!(d.check("slack", at(1300), FIVE_MIN).is_some());
    }
}
