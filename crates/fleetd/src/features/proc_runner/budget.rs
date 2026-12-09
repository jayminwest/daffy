//! A run's end on a budget refusal (`fleetd/procedures.md`, "Budgets",
//! K11): the model proxy answers the call with the refusal and the run
//! fails `budget` with its text; its VM goes, and the dispatch wakes for
//! the slot it frees. There is no wait and no auto resume.

use daffy_core::fleet::procedures::budget;
use daffy_core::procedure::journal::RunId;

use super::Runs;
use crate::Fleet;

/// Fails `run` `budget` with `message` (a refusal's), unless it has
/// ended, and removes its VM. A failed write is lost: the run's next call
/// is refused again.
pub(crate) async fn fail(fleet: &Fleet, run: RunId, message: String) {
    let runs = Runs::new(fleet);
    let Ok(freed) = runs.write(move |db| budget::fail(db, run, &message)).await else { return };
    runs.free(freed).await;
    runs.wake();
}
