//! The fleet events follower: each `fleet_events` row, once and in seq
//! order, after it commits. A row matches procedures' `trigger.fleet`
//! ([`super::triggers::match_fleet`]) and queues their runs; a `run_ended`
//! row notifies its targets ([`super::notify::ended`]). Both happen in the
//! transaction that moves the cursor (`proc_follow`), so a restart neither
//! loses nor repeats a run or a notice. An operator push is a `proc_push`
//! row that the alert pusher sends after the commit.

use std::time::Duration;

use super::ProcedureError;
use super::notify;
use super::runner::RunEnded;
use super::store::transaction;
use super::triggers::{Queue, depth_of, fleet_input, live, match_fleet, queue_each};
use crate::Seq;
use crate::fleet::FleetDb;
use crate::procedure::journal::RunId;

type Result<T> = std::result::Result<T, ProcedureError>;

/// The follower's settings.
#[derive(Debug, Clone)]
pub struct Follow {
    /// Whether triggers queue runs (`daffy.fleet.proc.enable`); off, rows
    /// are passed without a match.
    pub triggers: bool,
    pub queue: Queue,
    /// `daffy.fleet.dashboardUrl`, for the links of notices.
    pub dashboard: String,
    /// Rows per call.
    pub limit: u32,
}

impl Follow {
    /// The defaults with `max_depth` and `quiet`.
    #[must_use]
    pub fn new(triggers: bool, max_depth: u32, quiet: Duration, dashboard: &str) -> Self {
        Self {
            triggers,
            queue: Queue { max_depth, quiet },
            dashboard: dashboard.to_owned(),
            limit: 100,
        }
    }
}

/// What one call did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Followed {
    /// Rows passed; under `limit`: none is left.
    pub rows: usize,
    /// Runs the rows queued.
    pub runs: Vec<RunId>,
    /// `proc_push` rows written, for the alert pusher.
    pub pushes: usize,
    /// Whether an `inbound` row was queued: wake the agents' polls.
    pub inbound: bool,
}

/// Handles the rows after the cursor, at most `f.limit`, in one
/// transaction. `seed` gives each run its 32 random bytes.
///
/// # Errors
///
/// SQLite failures; a row of a known kind that does not decode.
pub fn follow(
    db: &mut FleetDb,
    f: &Follow,
    seed: &mut dyn FnMut() -> [u8; 32],
) -> Result<Followed> {
    let cursor: i64 = db.db().query_row("SELECT seq FROM proc_follow", [], |r| r.get(0))?;
    let events = db.events(Seq(u64::try_from(cursor).unwrap_or(0)), f.limit)?;
    let Some(last) = events.last().map(|e| e.seq) else { return Ok(Followed::default()) };
    transaction(db, |tx| {
        let metas = if f.triggers { live(tx.db())? } else { Vec::new() };
        let mut out = Followed { rows: events.len(), ..Followed::default() };
        for e in &events {
            let names = match_fleet(e, &metas);
            if !names.is_empty() {
                let input = fleet_input(tx.now(), e);
                let depth = depth_of(tx.db(), e)?;
                out.runs
                    .extend(queue_each(tx, &names, "fleet", (&input, depth), f.queue, seed)?.runs);
            }
            if let Some(ended) = e.payload::<RunEnded>()? {
                let n = notify::ended(tx, &ended, &f.dashboard)?;
                out.inbound |= !n.agents.is_empty();
                out.pushes += usize::from(n.push);
            }
        }
        let moved = tx.db().execute(
            "UPDATE proc_follow SET seq = ?1 WHERE seq = ?2",
            rusqlite::params![i64::try_from(last.get()).unwrap_or(i64::MAX), cursor],
        )?;
        if moved != 1 {
            // Another follower moved it: this transaction must not commit.
            return Err(crate::fleet::FleetError::Storage {
                detail: "proc_follow moved under the follower".into(),
            }
            .into());
        }
        Ok(out)
    })
}
