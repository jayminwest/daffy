//! Waits between retries of a failed model call (`core/step.md`, "Calls to
//! fleetd"): 1 s, doubled each time, ceiling 60 s. A `retry-after` sets the
//! next wait, up to the ceiling. Each wait is cut by a random amount of up to
//! 20 %, so the agents of a fleet do not retry in step (O26). A wait also ends
//! early on the loop's pause and kill signals, which a [`Sleep`] gives as
//! [`Sleep::interrupted`]. The wait itself goes through a [`Sleep`], so tests
//! move a [`FakeClock`] instead of waiting on wall time.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::Duration;

use crate::FakeClock;

/// The first wait.
pub const FIRST: Duration = Duration::from_secs(1);
/// The longest wait.
pub const CEILING: Duration = Duration::from_secs(60);
/// The most a wait is cut, in percent of it.
const JITTER_PERCENT: u64 = 20;

/// The future a [`Sleep`] returns.
pub type SleepFuture<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// Waits for a duration. agentd gives [`TokioSleep`]; tests give
/// [`FakeSleep`]. A retry wait ends early when [`Sleep::interrupted`]
/// resolves first (`core/step.md`, "Calls to fleetd").
pub trait Sleep: Send + Sync {
    /// Resolves after `d`.
    fn sleep(&self, d: Duration) -> SleepFuture<'_>;

    /// Resolves when the loop is paused or stopped: a wait between retries
    /// ends early on those signals, so an operator pause or a `kill` stops
    /// the agent during an outage and no try starts after it
    /// (`core/step.md`, "Calls to fleetd"). A sleeper with no loop, such as
    /// [`TokioSleep`], never resolves it.
    fn interrupted(&self) -> SleepFuture<'_> {
        Box::pin(std::future::pending::<()>())
    }
}

/// Waits for `wait`, and says whether `signal` ended it first. The signal is
/// polled first, so one that is already in effect wins over a wait that is
/// already over: no try starts after a pause, even one that lands as the
/// wait begins.
pub(super) async fn signalled(mut wait: SleepFuture<'_>, mut signal: SleepFuture<'_>) -> bool {
    std::future::poll_fn(move |cx| {
        if signal.as_mut().poll(cx).is_ready() {
            return Poll::Ready(true);
        }
        wait.as_mut().poll(cx).map(|()| false)
    })
    .await
}

/// Waits on tokio's timer.
#[derive(Debug, Default, Clone, Copy)]
pub struct TokioSleep;

impl Sleep for TokioSleep {
    fn sleep(&self, d: Duration) -> SleepFuture<'_> {
        Box::pin(tokio::time::sleep(d))
    }
}

/// Moves a [`FakeClock`] forward by each wait at once, and records the waits.
/// While it is interrupted, each wait ends at once: the loop is paused or
/// stopped.
#[derive(Debug)]
pub struct FakeSleep {
    clock: Arc<FakeClock>,
    waits: Mutex<Vec<Duration>>,
    interrupted: AtomicBool,
}

impl FakeSleep {
    /// A sleeper that moves `clock`.
    #[must_use]
    pub fn new(clock: Arc<FakeClock>) -> Self {
        Self { clock, waits: Mutex::default(), interrupted: AtomicBool::new(false) }
    }

    /// Every wait so far, in order.
    #[must_use]
    pub fn waits(&self) -> Vec<Duration> {
        self.waits.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Ends each wait at once, as a pause or a stop of the loop does
    /// (`core/step.md`, "Calls to fleetd").
    pub fn interrupt(&self) {
        self.interrupted.store(true, Ordering::SeqCst);
    }

    /// Ends no wait early again: the resume.
    pub fn resume(&self) {
        self.interrupted.store(false, Ordering::SeqCst);
    }
}

impl Sleep for FakeSleep {
    fn sleep(&self, d: Duration) -> SleepFuture<'_> {
        self.waits.lock().unwrap_or_else(PoisonError::into_inner).push(d);
        self.clock.advance(d);
        Box::pin(std::future::ready(()))
    }

    fn interrupted(&self) -> SleepFuture<'_> {
        let interrupted = self.interrupted.load(Ordering::SeqCst);
        Box::pin(async move {
            if interrupted {
                return;
            }
            std::future::pending::<()>().await;
        })
    }
}

/// The wait before each retry of one step.
#[derive(Debug, Clone)]
pub(super) struct Backoff {
    next: Duration,
    /// The splitmix64 state: the source of each wait's jitter. agentd seeds
    /// it from the clock and the step, so the agents of a fleet do not retry
    /// in step; a test's `FakeClock` makes it fixed.
    jitter: u64,
}

impl Backoff {
    /// The waits of one step; `seed` is the source of their jitter.
    pub(super) fn new(seed: u64) -> Self {
        Self { next: FIRST, jitter: seed }
    }

    /// The next wait: `retry_after` up to the ceiling if given, else the
    /// doubled wait, cut by a random amount of up to [`JITTER_PERCENT`] of it
    /// (O26). Each call doubles the base for the next one.
    pub(super) fn next(&mut self, retry_after: Option<Duration>) -> Duration {
        let base = self.next;
        self.next = (base * 2).min(CEILING);
        self.cut(retry_after.unwrap_or(base).min(CEILING))
    }

    /// `d` cut by a random amount of up to [`JITTER_PERCENT`] of it.
    fn cut(&mut self, d: Duration) -> Duration {
        cut_by(d, self.random())
    }

    /// splitmix64: enough randomness for a jitter, no dependency.
    fn random(&mut self) -> u64 {
        self.jitter = self.jitter.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.jitter;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// `d` cut by `random`'s share of up to [`JITTER_PERCENT`] of it: a whole
/// number of milliseconds.
fn cut_by(d: Duration, random: u64) -> Duration {
    let ms = u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    let span = ms * JITTER_PERCENT / 100;
    if span == 0 {
        return d;
    }
    Duration::from_millis(ms - random % (span + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Clock as _;

    /// The base waits, each within a fifth below its base (the jitter).
    fn assert_jittered(waits: &[Duration], base: &[u64]) {
        assert_eq!(waits.len(), base.len(), "{waits:?}");
        for (w, b) in waits.iter().zip(base) {
            let ms = u64::try_from(w.as_millis()).unwrap();
            assert!(ms <= b * 1000, "{ms} ms is more than {b} s");
            assert!(ms >= b * (1000 - 10 * JITTER_PERCENT), "{ms} ms is cut past 20 % of {b} s");
        }
    }

    #[test]
    fn doubles_from_one_second_to_a_sixty_second_ceiling() {
        let mut b = Backoff::new(7);
        let waits: Vec<Duration> = (0..9).map(|_| b.next(None)).collect();
        assert_jittered(&waits, &[1, 2, 4, 8, 16, 32, 60, 60, 60]);
    }

    #[test]
    fn retry_after_sets_the_next_wait_up_to_the_ceiling() {
        let mut b = Backoff::new(7);
        let seven = b.next(Some(Duration::from_secs(7)));
        let ceiling = b.next(Some(Duration::from_mins(10)));
        let four = b.next(None);
        assert_jittered(&[seven], &[7]);
        assert_jittered(&[ceiling], &[60]);
        assert_jittered(&[four], &[4]);
    }

    #[test]
    fn a_cut_is_a_whole_number_of_milliseconds_within_a_fifth() {
        let sec = Duration::from_secs(1);
        assert_eq!(cut_by(sec, 0), sec, "a zero share cuts nothing");
        assert_eq!(cut_by(sec, 200), Duration::from_millis(800), "the whole fifth");
        assert_eq!(cut_by(sec, 1), Duration::from_millis(999));
        assert_eq!(cut_by(sec, 1_234), Duration::from_millis(972));
        assert_eq!(cut_by(Duration::ZERO, 5), Duration::ZERO);
    }

    #[test]
    fn two_seeds_give_two_sequences() {
        let mut a = Backoff::new(1);
        let mut b = Backoff::new(2);
        let (first, second): (Vec<Duration>, Vec<Duration>) =
            (0..3).map(|_| (a.next(None), b.next(None))).unzip();
        assert_ne!(first, second, "the agents of a fleet retry out of step");
        assert_jittered(&first, &[1, 2, 4]);
    }

    #[tokio::test]
    async fn fake_sleep_moves_the_clock_and_records_the_wait() {
        let clock = Arc::new(FakeClock::default());
        let sleep = FakeSleep::new(clock.clone());
        sleep.sleep(Duration::from_secs(5)).await;
        assert_eq!(clock.now().saturating_since(FakeClock::START), Duration::from_secs(5));
        assert_eq!(sleep.waits(), [Duration::from_secs(5)]);
    }

    /// A wait that is over, and a signal that never comes.
    fn ready() -> SleepFuture<'static> {
        Box::pin(std::future::ready(()))
    }

    fn never() -> SleepFuture<'static> {
        Box::pin(std::future::pending::<()>())
    }

    #[tokio::test]
    async fn a_signal_that_is_in_effect_wins_over_a_wait_that_is_over() {
        assert!(!signalled(ready(), never()).await, "a wait with no signal ends it");
        assert!(signalled(never(), ready()).await, "a signal with no wait left ends it");
        assert!(signalled(ready(), ready()).await, "a signal already in effect wins");
    }

    #[tokio::test]
    async fn fake_sleep_interrupts_each_wait_until_the_resume() {
        let clock = Arc::new(FakeClock::default());
        let sleep = FakeSleep::new(clock);
        assert!(!signalled(ready(), sleep.interrupted()).await);
        sleep.interrupt();
        assert!(signalled(ready(), sleep.interrupted()).await, "paused: the wait ends at once");
        sleep.resume();
        assert!(!signalled(ready(), sleep.interrupted()).await);
    }

    #[tokio::test(start_paused = true)]
    async fn tokio_sleep_waits_on_tokio_time() {
        let start = tokio::time::Instant::now();
        TokioSleep.sleep(Duration::from_secs(3)).await;
        assert!(start.elapsed() >= Duration::from_secs(3));
    }
}
