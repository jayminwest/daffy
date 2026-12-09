//! The procedure's row beyond its versions (`fleetd/procedures.md`,
//! "Tables"): `rm` (a tombstone, `deleted_at`) and `enabled`.
//!
//! A deleted procedure keeps every row: its versions and runs stay
//! readable (`show`, `log`, `diff`, `runs`), `ls` omits it, a save or
//! revert answers [`ProcedureError::Deleted`], and `add` brings it back
//! with its next version (`store::add`). No trigger queues a run of it.

use rusqlite::params;

use super::store::{live, transaction};
use super::{ProcedureDeleted, ProcedureDisabled, ProcedureEnabled, ProcedureError};
use crate::fleet::{Actor, FleetDb};

type Result<T> = std::result::Result<T, ProcedureError>;

/// Deletes procedure `name`, by `by`: sets `deleted_at` and appends
/// `procedure_deleted`. No row is removed.
///
/// # Errors
///
/// [`ProcedureError::NotFound`], [`ProcedureError::Deleted`] (already
/// deleted), [`ProcedureError::Busy`] while a run of it has not ended;
/// SQLite failures. Nothing is written then.
pub fn remove(db: &mut FleetDb, name: &str, by: &Actor) -> Result<()> {
    transaction(db, |tx| {
        live(tx.db(), name)?;
        let mut stmt = tx.db().prepare_cached(
            "SELECT id FROM runs WHERE procedure = ?1
               AND status NOT IN ('succeeded', 'failed', 'cancelled') ORDER BY id",
        )?;
        let runs = stmt
            .query_map([name], |r| r.get::<_, i64>(0))?
            .map(|r| r.map(|id| u64::try_from(id).unwrap_or(0)))
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        if !runs.is_empty() {
            return Err(ProcedureError::Busy { name: name.to_owned(), runs });
        }
        tx.db().execute(
            "UPDATE procedures SET deleted_at = ?2, deleted_by = ?3 WHERE name = ?1",
            params![name, tx.now().as_millis(), by.to_string()],
        )?;
        tx.append(by, None, &ProcedureDeleted { procedure: name.to_owned() })?;
        Ok(())
    })
}

/// Sets whether triggers may queue runs of `name`, by `by`. Whether it
/// changed: an unchanged flag writes nothing and appends no event.
///
/// # Errors
///
/// [`ProcedureError::NotFound`], [`ProcedureError::Deleted`]; SQLite failures.
pub fn set_enabled(db: &mut FleetDb, name: &str, enabled: bool, by: &Actor) -> Result<bool> {
    transaction(db, |tx| {
        live(tx.db(), name)?;
        let changed = tx.db().execute(
            "UPDATE procedures SET enabled = ?2 WHERE name = ?1 AND enabled != ?2",
            params![name, enabled],
        )? > 0;
        if changed {
            let procedure = name.to_owned();
            if enabled {
                tx.append(by, None, &ProcedureEnabled { procedure })?;
            } else {
                tx.append(by, None, &ProcedureDisabled { procedure })?;
            }
        }
        Ok(changed)
    })
}
