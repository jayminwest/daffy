//! The kill switch over runs (`fleetd/procedures.md`, "Failure modes":
//! "The kill switch is set"): while it is on, every run not ended is
//! `cancelled` `kill_switch` and its live pass ends `cancelled`. The
//! triggers' refusal is `queue`'s.

use rusqlite::params;

use super::ProcedureError;
use super::runner::{ENDED, Freed, Terminal, finish};
use super::store::transaction;
use crate::fleet::supervision::kill_switch;
use crate::fleet::{Actor, FleetDb};
use crate::procedure::journal::RunId;
use crate::procedure::passes::End;

/// With the kill switch on, cancels each run not ended (`kill_switch`, by
/// fleetd) and returns the VMs of the passes that ended; else nothing.
///
/// # Errors
///
/// SQLite failures.
pub fn cancel_all(db: &mut FleetDb) -> Result<Vec<Freed>, ProcedureError> {
    if !kill_switch(db.db())? {
        return Ok(Vec::new());
    }
    transaction(db, |tx| {
        let ids: Vec<i64> = {
            let mut stmt = tx.db().prepare_cached(
                "SELECT id FROM runs WHERE status NOT IN (?1, ?2, ?3) ORDER BY id",
            )?;
            stmt.query_map(params![ENDED[0], ENDED[1], ENDED[2]], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        let end = Terminal::Cancelled {
            code: "kill_switch".into(),
            message: "the kill switch was set".into(),
        };
        let mut freed = Vec::new();
        for id in ids {
            let run = RunId(u64::try_from(id).unwrap_or(0));
            freed.extend(finish(tx, run, &end, End::Cancelled, &Actor::Fleetd)?);
        }
        Ok(freed)
    })
}
