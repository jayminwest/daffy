//! The schedule trigger (`fleetd/procedures.md`, "Triggers"): a look
//! every [`EVERY`], and at start. Each look marks each due entry
//! (`daffy_core::fleet::procedures::schedule`), then queues its run
//! through [`start_run`], trigger `schedule`, by fleetd. A refusal is
//! `run_refused`, as for every trigger.

use std::time::Duration;

use daffy_core::fleet::Actor;
use daffy_core::fleet::procedures::schedule::{self, SCHEMA};

use super::{Runs, start_run};
use crate::fleet::error_body;
use crate::{Feature, Parts, blocking, no_recover};

/// The `schedule_state` table; the look is [`super::FEATURE`]'s task.
pub const FEATURE: Feature =
    Feature { schema: SCHEMA, recover: no_recover, mount: |_| Parts::new() };

/// How often fleetd looks: well within `schedule::ON_TIME`, so a fire is
/// missed only when fleetd was down or the kill switch on.
const EVERY: Duration = Duration::from_secs(15);

/// The task: until the stop.
pub(super) async fn schedule(runs: Runs) {
    loop {
        look(&runs).await;
        tokio::select! {
            () = tokio::time::sleep(EVERY) => {}
            () = runs.fleet.stopping() => return,
        }
    }
}

/// One look now, for tests that move the clock.
#[cfg(test)]
pub(crate) async fn tick(fleet: &crate::Fleet) {
    look(&Runs::new(fleet)).await;
}

/// Marks each due entry and queues its run. A failure is left for the
/// next look.
async fn look(runs: &Runs) {
    let (fleet, now) = (runs.fleet.clone(), runs.fleet.clock().now());
    let due = blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        schedule::due(db.db(), now).map_err(|e| super::body(&e))
    })
    .await
    .unwrap_or_default();
    for d in due {
        let mark = d.clone();
        if runs.write(move |db| schedule::mark(db, &mark)).await.is_err() {
            continue;
        }
        if let Some(at) = d.run {
            let input = schedule::schedule_input(&d.entry, at);
            let _ = start_run(&runs.fleet, &d.procedure, "schedule", Actor::Fleetd, input, 0).await;
        }
    }
}
