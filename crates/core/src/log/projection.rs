//! Projection tables (`core/log.md`, "Projection tables"): tables derived from
//! the log, written in the transaction of each event, and rebuilt from the log
//! when their schema version changes (`agentd/startup.md` step 6).
//!
//! Each projection has a name and a version. The `projection_versions` table
//! holds the version that built each table. A projection table is not a
//! migration: it can be dropped and made again from the log at any time, so
//! it is outside [`MIGRATIONS`](super::MIGRATIONS) and invariant 7.

use std::collections::BTreeMap;

use rusqlite::{Connection, TransactionBehavior, params};

use super::{Event, Result, Store, store};

/// A table derived from the log. [`Projection::apply`] runs in the transaction
/// of each appended event, so the table and the log never disagree. It must
/// not write to `events`.
///
/// Invariant 9: the tables equal a replay of the whole log through `apply` on
/// empty tables. Bump [`Projection::version`] whenever `schema` or `apply`
/// changes; the next start then rebuilds that projection. Only stale
/// projections are rebuilt, so a projection whose `apply` reads another
/// projection's tables must bump its version whenever that one does.
pub trait Projection: Send {
    /// Unique among projections. The key of its row in `projection_versions`.
    fn name(&self) -> &'static str;

    /// The schema version of the tables and of `apply`.
    fn version(&self) -> u32;

    /// The tables (and virtual tables) it owns. A rebuild drops them.
    fn tables(&self) -> &'static [&'static str];

    /// SQL that creates the tables and their indexes on a DB without them.
    fn schema(&self) -> &'static str;

    /// Updates the tables for `event`, which is not yet committed.
    ///
    /// # Errors
    ///
    /// Any error aborts the whole transaction: no event is written.
    fn apply(&self, db: &Connection, event: &Event) -> Result<()>;
}

/// The projections every store has: the search index (`core/log.md`,
/// "Search index"), `state_versions` and `archive` (`core/state.md`), the
/// `inbox` and `timers` tables (`core/inbox.md`) and `background_jobs`
/// (`core/step.md`, "Backgrounded tools"). Modules add their own with
/// [`Store::add_projection`].
pub(super) fn builtin() -> Vec<Box<dyn Projection>> {
    vec![
        Box::new(super::fts::SearchIndex),
        Box::new(crate::state::Versions),
        Box::new(crate::state::Archive),
        Box::new(crate::inbox::InboxTable),
        Box::new(crate::inbox::TimersTable),
        Box::new(crate::background::JobsTable),
    ]
}

const META: &str = "CREATE TABLE IF NOT EXISTS projection_versions (
  name    TEXT    PRIMARY KEY,
  version INTEGER NOT NULL
)";

/// Events read per batch during a rebuild.
const BATCH: i64 = 1_000;

fn stored_versions(db: &Connection) -> Result<BTreeMap<String, u32>> {
    let mut stmt = db.prepare("SELECT name, version FROM projection_versions")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Drops and creates every projection's tables, replays the log through
/// them, and records their versions, forgetting the version rows of
/// projections this binary does not know. Run inside a transaction.
pub(super) fn rebuild(db: &Connection, projections: &[Box<dyn Projection>]) -> Result<()> {
    db.execute("DELETE FROM projection_versions", [])?;
    let all: Vec<&dyn Projection> = projections.iter().map(Box::as_ref).collect();
    rebuild_tables(db, &all)
}

/// The projections of `projections` that no version row records, or that
/// record another version: the ones a rebuild must remake.
fn stale_projections<'a>(
    projections: &'a [Box<dyn Projection>],
    stored: &BTreeMap<String, u32>,
) -> Vec<&'a dyn Projection> {
    projections
        .iter()
        .filter(|p| stored.get(p.name()).is_none_or(|v| *v != p.version()))
        .map(Box::as_ref)
        .collect()
}

/// Drops and creates the tables of `projections`, replays the log through
/// them, and records their versions. The other projections keep their tables
/// and their version rows. Run inside a transaction.
fn rebuild_tables(db: &Connection, projections: &[&dyn Projection]) -> Result<()> {
    for p in projections {
        for table in p.tables() {
            db.execute_batch(&format!("DROP TABLE IF EXISTS \"{table}\""))?;
        }
        db.execute_batch(p.schema())?;
    }
    let max: i64 = db.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;
    let mut lo = 1;
    while lo <= max {
        let hi = lo.saturating_add(BATCH - 1);
        for event in &store::read_on(db, lo, hi)? {
            for p in projections {
                p.apply(db, event)?;
            }
        }
        lo = hi.saturating_add(1);
    }
    for p in projections {
        db.execute(
            "INSERT OR REPLACE INTO projection_versions (name, version) VALUES (?1, ?2)",
            params![p.name(), p.version()],
        )?;
    }
    Ok(())
}

/// Every row of every table of `projections`, sorted, as text. Two equal
/// snapshots mean equal tables, whatever the row order.
fn snapshot(db: &Connection, projections: &[Box<dyn Projection>]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for p in projections {
        for table in p.tables() {
            let mut stmt = db.prepare(&format!("SELECT * FROM \"{table}\""))?;
            let n = stmt.column_count();
            let mut rows: Vec<String> = stmt
                .query_map([], |r| {
                    let cols = (0..n)
                        .map(|i| r.get::<_, rusqlite::types::Value>(i).map(|v| format!("{v:?}")))
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok(format!("{table}: {}", cols.join(" | ")))
                })?
                .collect::<rusqlite::Result<_>>()?;
            rows.sort();
            out.extend(rows);
        }
    }
    Ok(out)
}

impl Store {
    /// Startup step 6: makes the projection tables match this binary. A
    /// registered projection that no version row records, or that records
    /// another version, is dropped and rebuilt from the log; every other
    /// projection keeps its tables and its rows. Forgets the version rows of
    /// projections this binary does not know, so that the binary which knows
    /// them rebuilds them after this one appended events.
    ///
    /// [`Store::transaction`] runs it first after each
    /// [`Store::add_projection`], so a write never meets a missing table.
    ///
    /// Returns whether it rebuilt.
    ///
    /// # Errors
    ///
    /// SQLite failures, or an event the binary cannot read. Nothing changes then.
    pub fn open_projections(&mut self) -> Result<bool> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(META)?;
        let stored = stored_versions(&tx)?;
        for name in stored.keys() {
            if !self.projections.iter().any(|p| p.name() == name) {
                tx.execute("DELETE FROM projection_versions WHERE name = ?1", [name])?;
            }
        }
        let stale = stale_projections(&self.projections, &stored);
        let rebuilt = !stale.is_empty();
        if rebuilt {
            rebuild_tables(&tx, &stale)?;
        }
        tx.commit()?;
        self.projections_ready = true;
        Ok(rebuilt)
    }

    /// Drops every projection table and rebuilds it from the log, in one
    /// transaction (`core/log.md`, `rebuild_projections`).
    ///
    /// # Errors
    ///
    /// SQLite failures, or an event the binary cannot read. Nothing changes then.
    pub fn rebuild_projections(&mut self) -> Result<()> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(META)?;
        rebuild(&tx, &self.projections)?;
        tx.commit()?;
        self.projections_ready = true;
        Ok(())
    }

    /// Invariant 9: whether every projection table equals a rebuild from the
    /// log. Rebuilds in a transaction that it then rolls back, so it changes
    /// nothing.
    ///
    /// # Errors
    ///
    /// SQLite failures, or an event the binary cannot read.
    pub fn projections_match_rebuild(&mut self) -> Result<bool> {
        if !self.projections_ready {
            self.open_projections()?;
        }
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = snapshot(&tx, &self.projections)?;
        rebuild(&tx, &self.projections)?;
        let after = snapshot(&tx, &self.projections)?;
        tx.rollback()?;
        Ok(before == after)
    }
}

#[cfg(test)]
#[path = "projection_tests.rs"]
mod tests;
