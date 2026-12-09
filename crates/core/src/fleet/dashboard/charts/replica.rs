//! The Context page's chart read of a replica: the request bytes of each
//! model step; and the count of its model steps, which decides whether a
//! subsession's pages have charts.

use rusqlite::{Connection, params};

use super::{STEPS, Window, count};
use crate::{Seq, Timestamp};

/// One model step's request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepBytes {
    /// The `step_started` event (a rerun is a point of its own).
    pub seq: Seq,
    pub step_id: Seq,
    pub ts: Timestamp,
    /// The request's size (`ModelInput.bytes`).
    pub bytes: u64,
}

/// The Context page's request bytes per model step.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestBytes {
    /// The last [`STEPS`] model steps of the window, in seq order.
    pub steps: Vec<StepBytes>,
    /// The `compaction_completed` events among them (seq after the first
    /// step's): a rule each.
    pub compactions: Vec<(Seq, Timestamp)>,
}

/// The model steps of the replica `db` in `window`
/// ([`RequestBytes`]), from its `step_started` events (by the
/// `events_kind` index).
///
/// # Errors
///
/// SQLite failures.
pub fn request_bytes(db: &Connection, window: Window) -> rusqlite::Result<RequestBytes> {
    let mut stmt = db.prepare_cached(
        "SELECT seq, step_id, ts, COALESCE(json_extract(payload, '$.input.bytes'), 0) FROM events
         WHERE kind = 'step_started' AND ts >= ?1 AND ts < ?2
           AND json_extract(payload, '$.kind.type') = 'model'
         ORDER BY seq DESC LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![window.since(), window.until(), STEPS], |r| {
        let seq = Seq(count(r.get(0)?));
        Ok(StepBytes {
            seq,
            step_id: r.get::<_, Option<i64>>(1)?.map_or(seq, |s| Seq(count(s))),
            ts: Timestamp::from_millis(r.get(2)?),
            bytes: count(r.get(3)?),
        })
    })?;
    let mut steps = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    steps.reverse();
    let Some(first) = steps.first().map(|s| s.seq) else { return Ok(RequestBytes::default()) };
    let mut stmt = db.prepare_cached(
        "SELECT seq, ts FROM events
         WHERE kind = 'compaction_completed' AND seq > ?1 AND ts < ?2 ORDER BY seq",
    )?;
    let first = i64::try_from(first.get()).unwrap_or(i64::MAX);
    let compactions = stmt
        .query_map(params![first, window.until()], |r| {
            Ok((Seq(count(r.get(0)?)), Timestamp::from_millis(r.get(1)?)))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(RequestBytes { steps, compactions })
}

/// The model steps the replica `db` ever started (`step_started` of a
/// model step, by the `events_kind` index; a rerun counts again). A
/// subsession with fewer than two has no charts (`fleetd/dashboard.md`,
/// "Charts").
///
/// # Errors
///
/// SQLite failures.
pub fn model_steps(db: &Connection) -> rusqlite::Result<u64> {
    db.prepare_cached(
        "SELECT COUNT(*) FROM events
         WHERE kind = 'step_started' AND json_extract(payload, '$.kind.type') = 'model'",
    )?
    .query_row([], |r| Ok(count(r.get(0)?)))
}
