//! Startup step 9 (`agentd/startup.md`): `step::recover()` with the last
//! logged definition, before the inbox opens (R14). Items that arrive over
//! the control socket meanwhile are received and wait.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use daffy_core::compaction;
use daffy_core::context::{self, ContextError};
use daffy_core::hooks::Sink;
use daffy_core::log::{Outputs, Source, Store};
use daffy_core::provider::{estimate, serialize};
use daffy_core::step::{RecoverError, Recovered, Remodel, Runner, Sleep};
use daffy_core::{Clock, Timestamp};
use tokio::runtime::Handle;

use crate::agent::{Defined, Facts};
use crate::files::Tracker;

/// What step 9 runs on.
pub(super) struct Recovery<'a> {
    pub store: &'a Arc<Mutex<Store>>,
    /// The last logged definition, with `Enabled` from the log.
    pub defined: &'a Defined,
    pub tracker: &'a Tracker,
    pub outputs: &'a Outputs,
    pub clock: &'a Arc<dyn Clock>,
    pub sleep: &'a Arc<dyn Sleep>,
    pub stderr: &'a Sink,
    /// The `ts` of the last event before this start.
    pub before: Option<Timestamp>,
}

/// How long agentd was down at `now`: 0 for a first start, or when the wall
/// clock is earlier than the last event (`agentd/startup.md`, "Failures").
pub(super) fn down(before: Option<Timestamp>, now: Timestamp) -> Duration {
    before.map_or(Duration::ZERO, |ts| now.saturating_since(ts))
}

/// The request of an in-flight model step to rerun: the context of the
/// head, whose tail holds the step's `inbox_delivered`; for a fork step
/// (source `compaction:<started>`), the fork's request.
fn remodel(defined: &Defined, store: &Store, source: &Source) -> Result<Remodel, ContextError> {
    let def = &defined.loaded.def;
    let (request, turn_steps) = match compaction::fork_of(source) {
        Some(started) => {
            let request = compaction::fork_request(store, started, def, &defined.zone)?;
            (request, 1)
        }
        None => {
            (context::build(store, store.head()?, def.max_tokens)?, Facts::of(store)?.turn_steps)
        }
    };
    let bytes = u64::try_from(serialize(&request, &def.provider).len()).unwrap_or(u64::MAX);
    Ok(Remodel { request, tokens: estimate(bytes, &def.provider), turn_steps })
}

impl Recovery<'_> {
    /// Runs `recover()`. The step effects block, and a model rerun awaits,
    /// so this worker thread is handed over while the runtime's other tasks
    /// (the control socket) go on: `daffy status` answers during a long
    /// rerun.
    pub(super) fn run(&self, runtime: &Handle) -> Result<Recovered, RecoverError> {
        let d = self.defined;
        let mut runner = Runner {
            store: self.store,
            def: &d.loaded.def,
            registry: &d.registry,
            enabled: &d.enabled,
            hooks: &d.hooks,
            files: self.tracker,
            outputs: self.outputs,
            clock: self.clock.as_ref(),
            zone: &d.zone,
            provider: d.provider.as_ref(),
            sleep: self.sleep.as_ref(),
            source: Source::agentd(),
            stderr: &**self.stderr,
        };
        let down = down(self.before, self.clock.now());
        let remodel = |store: &Store, source: &Source| remodel(d, store, source);
        tokio::task::block_in_place(|| runtime.block_on(runner.recover(down, &remodel)))
    }
}
