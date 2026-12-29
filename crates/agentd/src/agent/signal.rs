//! The loop's wake, and the pause and stop that end a retry wait
//! (`agentd/loop.md`, "Pause" and "Stop"; `core/step.md`, "Calls to fleetd").

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use daffy_core::control;
use daffy_core::log::Store;
use daffy_core::step::{Sleep, SleepFuture};
use tokio::sync::Notify;

use super::lock;

/// What a wait shares with the loop: the wake, the pause and the stop. The
/// loop keeps one of these for the life of the process; a wait reads it
/// through [`LoopSleep`].
pub(crate) struct Signals {
    /// A new item, a control op or a stop: the idle loop looks again, and a
    /// wait looks at the pause again.
    wake: Notify,
    /// A stop was requested (`agentd/loop.md`, "Stop").
    stop: AtomicBool,
    /// The writer: the pause is the log's last `agent_paused` with no later
    /// `agent_resumed`, so it survives a restart (`agentd/loop.md`, "Pause").
    store: Arc<Mutex<Store>>,
}

impl Signals {
    pub(crate) fn new(store: Arc<Mutex<Store>>) -> Self {
        Self { wake: Notify::new(), stop: AtomicBool::new(false), store }
    }

    /// Wakes the loop. A wake with no waiter is kept for the next wait.
    pub(crate) fn wake(&self) {
        self.wake.notify_one();
    }

    /// Waits for [`Signals::wake`].
    pub(crate) async fn woken(&self) {
        self.wake.notified().await;
    }

    /// Whether a stop was requested.
    pub(crate) fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Requests a stop. `true` when this call made it: a second request does
    /// nothing (`agentd/loop.md`, "Stop").
    pub(crate) fn request_stop(&self) -> bool {
        !self.stop.swap(true, Ordering::SeqCst)
    }

    /// Whether the agent is paused now.
    fn paused(&self) -> bool {
        matches!(control::paused(&lock(&self.store)), Ok(Some(_)))
    }

    /// Whether the loop is paused or stopped now.
    fn interrupted(&self) -> bool {
        self.stopping() || self.paused()
    }

    /// Resolves when the loop is paused or stopped. A wake that leaves it
    /// neither keeps waiting, and the state is read before each wait: a
    /// signal that came before is not missed.
    async fn signal(&self) {
        loop {
            if self.interrupted() {
                return;
            }
            self.woken().await;
        }
    }
}

/// The agent's [`Sleep`]: its timer, and the loop's pause and stop for a wait
/// that ends early (`core/step.md`, "Calls to fleetd").
pub(crate) struct LoopSleep {
    timer: Arc<dyn Sleep>,
    signals: Arc<Signals>,
}

impl LoopSleep {
    pub(crate) fn new(timer: Arc<dyn Sleep>, signals: Arc<Signals>) -> Self {
        Self { timer, signals }
    }
}

impl Sleep for LoopSleep {
    fn sleep(&self, d: Duration) -> SleepFuture<'_> {
        self.timer.sleep(d)
    }

    fn interrupted(&self) -> SleepFuture<'_> {
        let signals = self.signals.clone();
        Box::pin(async move { signals.signal().await })
    }
}
