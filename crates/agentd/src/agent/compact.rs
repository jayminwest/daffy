//! The compaction actions of `next()` (`core/compaction.md`, `run` and
//! `resume`): `Compact(reason)` appends `compaction_started`; each
//! `ContinueFork` runs the fork's next step, as `compaction::plan` gives
//! it from the log, or ends the compaction. A step boundary passes between
//! fork steps, so a pause, a stop or a new definition takes effect there.

use daffy_core::compaction::{self, Plan};
use daffy_core::log::payloads::{AlertRaised, CompactionReason};
use daffy_core::provider::{estimate, serialize};
use daffy_core::step::ModelRequest;

use super::{Agent, LoopError, lock};

impl Agent {
    /// `Compact(reason)`: `compaction_started`, committed. An `Operator`
    /// request is then served.
    pub(super) fn start_compaction(&self, reason: CompactionReason) -> Result<(), LoopError> {
        self.shared.write(|s| compaction::start(s, reason))?;
        if reason == CompactionReason::Operator {
            self.shared.compact_started();
        }
        Ok(())
    }

    /// `ContinueFork`: one step of the fork in progress, or its end.
    pub(super) async fn continue_fork(&self) -> Result<(), LoopError> {
        let (def, zone) = (&self.now.loaded.def, &self.now.zone);
        let (open, plan) = {
            let store = lock(&self.shared.store);
            let Some(open) = compaction::open(&store)? else { return Ok(()) };
            let plan = compaction::plan(&store, open.started, def, zone)?;
            (open, plan)
        };
        let source = compaction::fork_source(open.started);
        let ended = match plan {
            Plan::Tools(calls) => {
                tokio::task::block_in_place(|| self.runner_of(source).run_parallel(&calls))?;
                return Ok(());
            }
            Plan::Model { request, steps } => {
                let bytes = serialize(&request, &def.provider).len();
                let call = ModelRequest {
                    request: &request,
                    tokens: estimate(u64::try_from(bytes).unwrap_or(u64::MAX), &def.provider),
                    turn_steps: steps + 1,
                    with: Vec::new(),
                };
                // A pause or a stop ends the fork step's retry wait: it stays
                // in flight, and the next `ContinueFork` reruns it with its own
                // `step_id` (`core/step.md`, "Calls to fleetd").
                let _ = self.runner_of(source).run_model(call).await?;
                return Ok(());
            }
            Plan::Complete(done) => {
                let prefix = self.now.render();
                let ended =
                    self.shared.write(|s| compaction::complete(s, &open, done, prefix, def))?;
                if let Some(head) = ended.head {
                    let gc = self.outputs.gc(&lock(&self.shared.store), head);
                    if let Err(e) = gc {
                        (self.shared.stderr)(&format!("agentd: cannot remove old outputs: {e}"));
                    }
                }
                ended
            }
            Plan::Fail(error) => {
                self.shared.write(|s| compaction::fail(s, open.started, &error, def))?
            }
        };
        self.alerts(&ended.alerts);
        Ok(())
    }

    /// Writes each alert's line, after its commit.
    fn alerts(&self, alerts: &[AlertRaised]) {
        for a in alerts {
            (self.shared.stderr)(&a.line());
        }
    }
}
