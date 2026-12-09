//! The Tools and Children pages' chart reads: tool steps by tool (a
//! replica's `steps` projection), gateway calls by tool
//! (`gateway_calls`), and the steps of each child (the Children table).

use rusqlite::{Connection, params};

use super::{Ranked, Window, ranked};
use crate::children::{ChildPath, Kind};
use crate::fleet::supervision::children::Child;

/// The children "Steps per child" shows: the last ones started.
pub const CHILDREN: usize = 30;

/// The tool steps of the replica `db` started in `window` and completed,
/// by tool, ok (outcome `ok`) and failed (any other outcome), most first
/// (then by tool). A step in flight counts for nothing.
///
/// # Errors
///
/// SQLite failures.
pub fn tool_steps(db: &Connection, window: Window) -> rusqlite::Result<Vec<Ranked>> {
    ranked(
        db,
        "SELECT s.tool, COUNT(*), COALESCE(SUM(s.outcome = 'ok'), 0)
         FROM steps s JOIN events b ON b.seq = s.step_id
         WHERE s.tool IS NOT NULL AND s.completed_seq IS NOT NULL AND b.ts >= ?1 AND b.ts < ?2
         GROUP BY 1 ORDER BY 2 DESC, 1",
        params![window.since(), window.until()],
    )
}

/// The gateway calls of `path` itself (`fleet.db`) started in `window`
/// and answered, by tool, ok (outcome `ok`) and failed (any other
/// outcome), most first (then by tool), by the `gateway_calls_agent_time`
/// index. A call still sent counts for nothing.
///
/// # Errors
///
/// SQLite failures.
pub fn gateway_calls(db: &Connection, path: &str, window: Window) -> rusqlite::Result<Vec<Ranked>> {
    ranked(
        db,
        "SELECT tool, COUNT(*), COALESCE(SUM(outcome = 'ok'), 0) FROM gateway_calls
         WHERE agent = ?3 AND started_at >= ?1 AND started_at < ?2 AND outcome IS NOT NULL
         GROUP BY 1 ORDER BY 2 DESC, 1",
        params![window.since(), window.until(), path],
    )
}

/// One column of "Steps per child".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildSteps {
    pub path: ChildPath,
    /// The steps in the child's replica (the Children table's).
    pub steps: u64,
    /// A subsession that ended with a status not `done` (`failed`,
    /// `ended`, `lost`): the mark under its column.
    pub marked: bool,
}

/// The columns of "Steps per child" from the rows of the Children table
/// (`supervision::children::list`): its first [`CHILDREN`], in its order
/// (running first, then the rest newest first), so a column and its row
/// are found in the same place. The range does not apply.
#[must_use]
pub fn steps_per_child(children: &[Child]) -> Vec<ChildSteps> {
    children
        .iter()
        .take(CHILDREN)
        .map(|c| ChildSteps {
            path: c.path.clone(),
            steps: c.steps,
            marked: c.kind == Kind::Subsession && c.ended_at.is_some() && c.status != "done",
        })
        .collect()
}
