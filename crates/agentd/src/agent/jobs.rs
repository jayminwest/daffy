//! The background job watcher (`core/step.md`, "Backgrounded tools";
//! `agentd/loop.md`, "Writer"): a thread that runs `Watch::poll` every
//! [`POLL`](super::POLL) and receives each ended job's `tool:<step_id>` item
//! through the shared inbox handle, like any channel. Startup step 11 runs
//! one poll before the thread starts.

use std::sync::{Arc, Weak};
use std::time::Duration;

use daffy_core::Clock;
use daffy_core::background::Watch;
use daffy_core::channels::InboxHandle as _;

use super::Shared;

/// One poll: every ended job's item into the inbox, the hold of each job
/// set from the pause state. Failures are lines on agentd's stderr; the
/// next poll tries again.
pub(crate) fn poll(shared: &Shared, watch: &mut Watch, clock: &dyn Clock) {
    let polled = match watch.poll(&shared.store, clock.now()) {
        Ok(polled) => polled,
        Err(e) => {
            (shared.stderr)(&format!("agentd: cannot read the background jobs: {e}"));
            return;
        }
    };
    for line in &polled.errors {
        (shared.stderr)(line);
    }
    for item in polled.items {
        let source = item.source.clone();
        if let Err(e) = shared.receive(item) {
            (shared.stderr)(&format!("agentd: cannot receive the result of {source}: {e}"));
        }
    }
}

/// Polls every `every` until the agent is dropped or stops.
pub(crate) fn spawn(
    shared: &Arc<Shared>,
    mut watch: Watch,
    clock: Arc<dyn Clock>,
    every: Duration,
) {
    let shared: Weak<Shared> = Arc::downgrade(shared);
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(every);
            let Some(shared) = shared.upgrade() else { return };
            if shared.stopping() {
                return;
            }
            poll(&shared, &mut watch, clock.as_ref());
        }
    });
}
