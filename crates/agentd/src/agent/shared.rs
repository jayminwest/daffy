//! What the loop shares with the tasks around it: the writer, the inbound
//! side of the inbox, the control ops, the stop and the signals that end a
//! retry wait (`agentd/loop.md`, "Writer" and "Stop").
//!
//! The writer is the one write connection, `Arc<Mutex<Store>>`. Each writer
//! (a step, a receive, a control op, a timer tool, the stop) holds the lock
//! for one transaction only, so a step's writes and a receive never
//! interleave in one transaction, and a receive never waits for a model
//! call. Every write goes through this one `Store`, so every projection sees
//! every event.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

use daffy_core::channels::InboxHandle;
use daffy_core::context::Render;
use daffy_core::control::Purged;
use daffy_core::definition::Definition;
use daffy_core::hooks::{HookPoint, Hooks, Sink, Subject};
use daffy_core::inbox::{self, Inbox};
use daffy_core::log::payloads::{AgentdStopping, InboxItem, StopCause};
use daffy_core::log::{EventKind, NewEvent, Store};
use daffy_core::step::Sleep;
use daffy_core::timefmt::Zone;
use daffy_core::{Clock, Seq};

use super::signal::{LoopSleep, Signals};
use crate::channels::cli::{Control, ControlError, StoreControl};

/// The definition fields that tasks outside the loop read, from the last
/// step boundary.
#[derive(Clone)]
pub(crate) struct Current {
    pub def: Definition,
    pub hooks: Hooks,
    pub zone: Zone,
    /// The prefix of this definition and binary (`compaction::prefix`) and
    /// its context function: what an emergency compaction stores. `None`
    /// during startup.
    pub prefix: Option<Render>,
}

/// The loop's shared half. Front ends hold it as an [`InboxHandle`] and a
/// [`Control`].
pub struct Shared {
    /// The writer.
    pub(crate) store: Arc<Mutex<Store>>,
    current: RwLock<Current>,
    /// For `receive` only: `deliver` and `fire_due` are the loop's.
    inbox: Inbox,
    /// The wake, the pause and the stop: the idle loop looks again, and a
    /// retry wait of a model step ends (`core/step.md`, "Calls to fleetd").
    signals: Arc<Signals>,
    stopped: AtomicBool,
    /// A `daffy compact` (no `emergency`) waits for the next boundary.
    compact: Arc<AtomicBool>,
    clock: Arc<dyn Clock>,
    sleep: Arc<dyn Sleep>,
    pub(crate) stderr: Sink,
    /// Ends the process when `loop.stop_grace` passes with a step running.
    exit: Box<dyn Fn() + Send + Sync>,
}

/// A poisoned lock means a writer panicked mid-transaction; SQLite rolled
/// that transaction back, so the store is still whole.
pub(crate) fn lock(store: &Mutex<Store>) -> MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    pub(crate) fn new(
        store: Arc<Mutex<Store>>,
        current: Current,
        inbox: Inbox,
        sleep: Arc<dyn Sleep>,
        clock: Arc<dyn Clock>,
        stderr: Sink,
        exit: Box<dyn Fn() + Send + Sync>,
    ) -> Self {
        // The sleeper of the loop: its waits end on the pause and the stop,
        // which are the signals' (`core/step.md`, "Calls to fleetd").
        let signals = Arc::new(Signals::new(store.clone()));
        let sleep: Arc<dyn Sleep> = Arc::new(LoopSleep::new(sleep, signals.clone()));
        Self {
            store,
            current: RwLock::new(current),
            inbox,
            signals,
            stopped: AtomicBool::new(false),
            compact: Arc::default(),
            clock,
            sleep,
            stderr,
            exit,
        }
    }

    pub(crate) fn current(&self) -> Current {
        self.current.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub(crate) fn set_current(&self, current: Current) {
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = current;
    }

    /// Runs `f` on the writer.
    pub(crate) fn write<T>(&self, f: impl FnOnce(&mut Store) -> T) -> T {
        f(&mut lock(&self.store))
    }

    /// Wakes the idle loop. A wake with no waiter is kept for the next wait.
    pub(crate) fn wake(&self) {
        self.signals.wake();
    }

    /// Waits for [`Shared::wake`].
    pub(crate) async fn woken(&self) {
        self.signals.woken().await;
    }

    /// The loop's sleeper: a wait ends early on a pause or a stop
    /// (`core/step.md`, "Calls to fleetd").
    pub(crate) fn sleep(&self) -> Arc<dyn Sleep> {
        self.sleep.clone()
    }

    /// SIGTERM: the loop starts no new step. If a step still runs after
    /// `loop.stop_grace`, the stop is written and the process ends; the step
    /// stays in flight for recovery.
    pub fn request_stop(self: &Arc<Self>) {
        if !self.signals.request_stop() {
            return;
        }
        self.wake();
        let me = self.clone();
        tokio::spawn(async move {
            let grace = me.current().def.loop_.stop_grace;
            me.sleep.sleep(grace).await;
            if me.finish_stop() {
                (me.exit)();
            }
        });
    }

    /// Whether a stop was requested.
    #[must_use]
    pub fn stopping(&self) -> bool {
        self.signals.stopping()
    }

    /// Runs the `on_stop` hooks, then appends `agentd_stopping`, once.
    /// `true` if this call wrote it.
    pub(crate) fn finish_stop(&self) -> bool {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return false;
        }
        drop(self.current().hooks.run_notify(HookPoint::OnStop, &Subject::None));
        let stopping = AgentdStopping { reason: StopCause::Operator };
        let appended = self.write(|s| s.append(NewEvent::new(EventKind::AgentdStopping(stopping))));
        if let Err(e) = appended {
            (self.stderr)(&format!("agentd: cannot append agentd_stopping: {e}"));
        }
        true
    }

    /// Whether an `Operator` compaction is asked for.
    pub(crate) fn compact_requested(&self) -> bool {
        self.compact.load(Ordering::SeqCst)
    }

    /// The `Operator` compaction started: the request is served.
    pub(crate) fn compact_started(&self) {
        self.compact.store(false, Ordering::SeqCst);
    }

    fn control(&self) -> StoreControl {
        let Current { zone, prefix, .. } = self.current();
        StoreControl {
            store: self.store.clone(),
            zone,
            prefix,
            requested: self.compact.clone(),
            clock: self.clock.clone(),
        }
    }
}

impl InboxHandle for Shared {
    /// `Inbox::receive` with the hooks of the last boundary; then wakes the
    /// loop. The item waits for the next boundary (and for `Inbox::open`).
    fn receive(&self, item: InboxItem) -> inbox::Result<Seq> {
        let Current { def, hooks, .. } = self.current();
        let seq = self.write(|s| self.inbox.receive(s, &def, &hooks, item))?;
        self.wake();
        Ok(seq)
    }
}

impl Control for Shared {
    fn pause(&self, reason: &str) -> Result<Seq, ControlError> {
        let seq = self.control().pause(reason)?;
        self.wake();
        Ok(seq)
    }

    fn resume(&self) -> Result<Seq, ControlError> {
        let seq = self.control().resume()?;
        self.wake();
        Ok(seq)
    }

    fn compact(&self, emergency: bool, reason: &str) -> Result<Seq, ControlError> {
        let seq = self.control().compact(emergency, reason)?;
        self.wake();
        Ok(seq)
    }

    /// The loop need not wake: a purge changes no event at or after the
    /// head, so no context changes.
    fn purge(&self, needle: &str, reason: &str) -> Result<Purged, ControlError> {
        self.control().purge(needle, reason)
    }

    fn link_hold(&self, paused: bool, reason: &str) -> Result<Seq, ControlError> {
        let seq = self.control().link_hold(paused, reason)?;
        self.wake();
        Ok(seq)
    }
}
