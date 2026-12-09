//! Every time comes from a [`Clock`] (`core/tools.md`). The binaries give
//! [`SystemClock`], the real one; tests use [`FakeClock`], which moves only
//! when the test moves it (`milestones.md`, "Test setup"). Core logic never
//! reads the system time: it takes a `Clock`.

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::Timestamp;

/// The source of wall-clock time.
pub trait Clock: Send + Sync {
    /// The current time.
    fn now(&self) -> Timestamp;
}

/// The system wall clock, in unix ms. Can move backwards; order comes from `seq`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        let ms = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
            Err(before) => -i64::try_from(before.duration().as_millis()).unwrap_or(i64::MAX),
        };
        Timestamp(ms)
    }
}

/// A clock that starts at a fixed time and moves only when told to.
#[derive(Debug)]
pub struct FakeClock(AtomicI64);

impl FakeClock {
    /// The default start: 2026-01-01T00:00:00Z.
    pub const START: Timestamp = Timestamp(1_767_225_600_000);

    /// A clock stopped at `start`.
    #[must_use]
    pub fn new(start: Timestamp) -> Self {
        Self(AtomicI64::new(start.as_millis()))
    }

    /// Moves the clock forward by `d`.
    pub fn advance(&self, d: Duration) {
        let ms = i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
        let _ =
            self.0.try_update(Ordering::SeqCst, Ordering::SeqCst, |t| Some(t.saturating_add(ms)));
    }

    /// Sets the clock to `t`, also backwards (to test a clock that jumps).
    pub fn set(&self, t: Timestamp) {
        self.0.store(t.as_millis(), Ordering::SeqCst);
    }
}

impl Default for FakeClock {
    fn default() -> Self {
        Self::new(Self::START)
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        Timestamp(self.0.load(Ordering::SeqCst))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_clock_reads_a_plausible_wall_time() {
        // After 2026-01-01 and before 2100-01-01.
        let now = SystemClock.now().as_millis();
        assert!((1_767_225_600_000..4_102_444_800_000).contains(&now), "{now}");
    }

    #[test]
    fn stays_still_until_moved() {
        let clock = FakeClock::default();
        assert_eq!(clock.now(), FakeClock::START);
        assert_eq!(clock.now(), FakeClock::START);
        clock.advance(Duration::from_secs(90));
        assert_eq!(clock.now(), Timestamp(FakeClock::START.as_millis() + 90_000));
    }

    #[test]
    fn can_jump_backwards() {
        let clock = FakeClock::new(Timestamp(10_000));
        clock.set(Timestamp(5_000));
        assert_eq!(clock.now(), Timestamp(5_000));
        clock.advance(Duration::MAX);
        assert_eq!(clock.now(), Timestamp(i64::MAX));
    }

    #[test]
    fn works_behind_a_shared_trait_object() {
        let clock = std::sync::Arc::new(FakeClock::default());
        let dyn_clock: std::sync::Arc<dyn Clock> = clock.clone();
        clock.advance(Duration::from_millis(1));
        assert_eq!(dyn_clock.now(), Timestamp(FakeClock::START.as_millis() + 1));
    }
}
