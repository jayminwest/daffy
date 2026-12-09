//! Small value types shared by every module: log positions and wall-clock
//! times. On the wire both are plain integers (`core/log.md`, "Wire encoding").

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// An event's position in the log. The only ordering (`core/log.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Seq(pub u64);

impl Seq {
    /// The raw position.
    #[must_use]
    pub fn get(self) -> u64 {
        self.0
    }

    /// The position after this one.
    #[must_use]
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

impl fmt::Display for Seq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A wall-clock time: unix milliseconds, UTC. Information, not order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Timestamp(pub i64);

impl Timestamp {
    /// The time `ms` milliseconds after the unix epoch.
    #[must_use]
    pub fn from_millis(ms: i64) -> Self {
        Self(ms)
    }

    /// Milliseconds since the unix epoch.
    #[must_use]
    pub fn as_millis(self) -> i64 {
        self.0
    }

    /// This time plus `d`, clamped at the largest time.
    #[must_use]
    pub fn saturating_add(self, d: Duration) -> Self {
        Self(self.0.saturating_add(i64::try_from(d.as_millis()).unwrap_or(i64::MAX)))
    }

    /// Time from `earlier` to `self`; zero when `earlier` is later (clocks can go back).
    #[must_use]
    pub fn saturating_since(self, earlier: Self) -> Duration {
        let ms = self.0.saturating_sub(earlier.0);
        Duration::from_millis(u64::try_from(ms).unwrap_or(0))
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seq_orders_and_encodes_as_an_integer() {
        assert!(Seq(1) < Seq(2));
        assert_eq!(Seq(7).next(), Seq(8));
        assert_eq!(Seq(7).get(), 7);
        assert_eq!(serde_json::to_string(&Seq(42)).unwrap(), "42");
        assert_eq!(serde_json::from_str::<Seq>("42").unwrap(), Seq(42));
        assert_eq!(Seq(3).to_string(), "3");
    }

    #[test]
    fn timestamp_encodes_as_unix_ms() {
        let t = Timestamp::from_millis(1_767_225_600_000);
        assert_eq!(t.as_millis(), 1_767_225_600_000);
        assert_eq!(serde_json::to_string(&t).unwrap(), "1767225600000");
        assert_eq!(serde_json::from_str::<Timestamp>("5").unwrap(), Timestamp(5));
        assert_eq!(t.to_string(), "1767225600000");
    }

    #[test]
    fn timestamp_arithmetic_saturates() {
        let t = Timestamp(1_000);
        assert_eq!(t.saturating_add(Duration::from_secs(2)), Timestamp(3_000));
        assert_eq!(Timestamp(3_000).saturating_since(t), Duration::from_secs(2));
        // A clock that went back gives zero, not a panic (`agentd/startup.md`: down_ms is 0).
        assert_eq!(t.saturating_since(Timestamp(3_000)), Duration::ZERO);
        assert_eq!(Timestamp(i64::MAX).saturating_add(Duration::MAX), Timestamp(i64::MAX));
    }
}
