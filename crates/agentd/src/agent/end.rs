//! A subsession's end (`core/children.md`, "Subsession"): at its first
//! `GoIdle` it is done, and a pause by `Agentd` fails it. Either way it
//! writes its result file, then waits until fleetd has every event of its
//! log: nothing pushes the log once the unit is gone.

use daffy_core::Seq;
use daffy_core::children::subsession::Summary;
use daffy_core::control;
use daffy_core::log::payloads::PauseBy;
use tokio::sync::watch;

use super::{Action, Agent, LoopError, Tick, lock};
use crate::subsession::Ending;

/// What an agent that is a subsession has for its end.
pub(crate) struct Sub {
    pub(crate) ending: Ending,
    /// The last seq fleetd accepted from the replication task. Its end
    /// (the task stopped, or no fleetd) ends the wait.
    pub(crate) replicated: watch::Receiver<Seq>,
}

impl Agent {
    /// The end of a subsession at `action`, or `None` while it runs on (or
    /// this is no subsession).
    pub(super) async fn end(&mut self, action: &Action) -> Result<Option<Tick>, LoopError> {
        let Some(sub) = &self.subsession else { return Ok(None) };
        let failed = match action {
            Action::GoIdle => None,
            Action::Sleep => match control::paused(&lock(&self.shared.store))? {
                Some(p) if p.by == PauseBy::Agentd => Some(p.reason),
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        let end = |s: &Summary| failed.as_deref().map_or_else(|| s.done(), |r| s.failed(r));
        let last = {
            let store = lock(&self.shared.store);
            let model = &self.now.loaded.def.model;
            sub.ending.write(&store, end, model, self.clock.now()).map_err(LoopError::End)?;
            store.last_seq()?
        };
        let mut replicated = sub.replicated.clone();
        tokio::select! {
            // An error: the task stopped, so nothing more is pushed.
            _ = replicated.wait_for(|seq| *seq >= last) => {}
            () = self.stopped() => {}
        }
        Ok(Some(Tick::Ended))
    }

    /// A stop request.
    async fn stopped(&self) {
        while !self.shared.stopping() {
            self.shared.woken().await;
        }
    }
}
