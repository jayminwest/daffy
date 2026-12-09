//! Clear a poisoned step (`fleetd/dashboard.md`, "Poisoned steps"). A
//! poisoned step is complete and never runs again; a poisoned model step
//! also paused the agent by `Agentd`. A clear of step `s`:
//!
//! 1. The replica has `step_poisoned` for `s`, else
//!    [`SupError::NotPoisoned`] with the steps that are.
//! 2. If the last pause is by `Agentd` and its reason names `s`: a `resume`
//!    by `operator`, refused as every operator resume (invariant 7).
//! 3. `alert_acked` for the `poisoned` alert of `s`.
//!
//! Every check runs before the first write of the clear, so a refusal acks
//! and queues nothing. Only the copy of the replica's alerts (the watch's
//! work, [`alerts::scan`]) may run before a refusal of the resume.

use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

use super::acks::ack_in;
use super::operator::{by_actor, refuse_resume};
use super::{BY_OPERATOR, RESUME, SupError, alerts, known, queue_by};
use crate::Seq;
use crate::fleet::{Actor, AgentName, FleetDb, Result};

/// What a clear did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleared {
    /// The `resume` command's id, when the step's pause was the last one.
    pub resumed: Option<u64>,
    /// The `alert` rows it acknowledged now.
    pub acked: Vec<Seq>,
}

/// What the replica says about one step.
struct Found {
    /// Every poisoned step, in seq order.
    poisoned: Vec<Seq>,
    /// The replica seq of the step's `poisoned` alert.
    alert: Option<Seq>,
    /// The last pause is by `Agentd` and names the step.
    resume: bool,
}

fn seq_of(n: i64) -> Seq {
    Seq(u64::try_from(n).unwrap_or(0))
}

fn i64_of(seq: Seq) -> i64 {
    i64::try_from(seq.get()).unwrap_or(i64::MAX)
}

fn open(replica: &Path) -> rusqlite::Result<Option<Connection>> {
    if !replica.exists() {
        return Ok(None);
    }
    // Read-only: the replication feature is the replica's one writer.
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(replica, flags).map(Some)
}

/// The poisoned steps of the replica at `replica`, in seq order. An agent
/// with no replica yet has none.
///
/// # Errors
///
/// SQLite failures on a replica file that exists.
pub fn poisoned(replica: &Path) -> rusqlite::Result<Vec<Seq>> {
    open(replica)?.map_or_else(|| Ok(Vec::new()), |c| steps(&c))
}

fn steps(conn: &Connection) -> rusqlite::Result<Vec<Seq>> {
    let mut stmt = conn.prepare(
        "SELECT step_id FROM events WHERE kind = 'step_poisoned' AND step_id IS NOT NULL
         ORDER BY seq",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
    rows.map(|r| r.map(seq_of)).collect()
}

fn find(replica: &Path, step: Seq) -> rusqlite::Result<Found> {
    let Some(conn) = open(replica)? else {
        return Ok(Found { poisoned: Vec::new(), alert: None, resume: false });
    };
    let poisoned = steps(&conn)?;
    let at: Option<i64> = conn
        .query_row(
            "SELECT seq FROM events WHERE kind = 'step_poisoned' AND step_id = ?1",
            [i64_of(step)],
            |r| r.get(0),
        )
        .optional()?;
    let alert = match at {
        Some(at) => alert_after(&conn, at)?,
        None => None,
    };
    let last: Option<(String, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT kind, json_extract(payload, '$.by'), json_extract(payload, '$.reason')
             FROM events WHERE kind IN ('agent_paused', 'agent_resumed')
             ORDER BY seq DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let resume = last.is_some_and(|(kind, by, reason)| {
        kind == "agent_paused"
            && by.as_deref() == Some("agentd")
            && names_step(reason.as_deref().unwrap_or(""), step)
    });
    Ok(Found { poisoned, alert, resume })
}

/// The `poisoned` `alert_raised` of the `step_poisoned` at replica seq
/// `at`: core/step raises it in the same transaction, so it is the first
/// one after.
fn alert_after(conn: &Connection, at: i64) -> rusqlite::Result<Option<Seq>> {
    let seq: Option<i64> = conn
        .query_row(
            "SELECT seq FROM events WHERE kind = 'alert_raised' AND seq > ?1
             AND json_extract(payload, '$.code') = 'poisoned' ORDER BY seq LIMIT 1",
            [at],
            |r| r.get(0),
        )
        .optional()?;
    Ok(seq.map(seq_of))
}

/// A poisoned step, as its alert box shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoisonedStep {
    pub step: Seq,
    /// The replica seq of its `poisoned` alert (`Alert::seq` of its
    /// `fleet.db` copy).
    pub alert: Seq,
    /// The tool's name from its `step_started`; `model` for a model step.
    pub tool: String,
    /// The attempts that crashed agentd (`step_poisoned`).
    pub attempts: u32,
    /// The last error recorded before a crash, if any.
    pub last_error: Option<String>,
}

/// Each poisoned step of the replica at `replica` that has its `poisoned`
/// alert, in seq order: the dashboard puts the step's tool, attempts and
/// last error, and "Clear poisoned step", in that alert's box.
///
/// # Errors
///
/// SQLite failures on a replica file that exists.
pub fn alerts(replica: &Path) -> rusqlite::Result<Vec<PoisonedStep>> {
    let Some(conn) = open(replica)? else { return Ok(Vec::new()) };
    let mut stmt = conn.prepare(
        "SELECT p.step_id, p.seq, json_extract(p.payload, '$.attempts'),
                json_extract(p.payload, '$.last_error'),
                (SELECT coalesce(json_extract(s.payload, '$.kind.name'),
                                 json_extract(s.payload, '$.kind.type'))
                 FROM events s WHERE s.seq = p.step_id AND s.kind = 'step_started')
         FROM events p WHERE p.kind = 'step_poisoned' AND p.step_id IS NOT NULL
         ORDER BY p.seq",
    )?;
    let rows = stmt.query_map([], |r| {
        let found: (i64, i64, Option<i64>, Option<String>, Option<String>) =
            (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
        Ok(found)
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (step, at, attempts, last_error, tool) = row?;
        if let Some(alert) = alert_after(&conn, at)? {
            let attempts = attempts.and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
            let tool = tool.unwrap_or_default();
            out.push(PoisonedStep { step: seq_of(step), alert, tool, attempts, last_error });
        }
    }
    Ok(out)
}

/// Whether `reason` names step `step` (`model step 4: …`, not `step 41`).
fn names_step(reason: &str, step: Seq) -> bool {
    let word = format!("step {step}");
    reason
        .match_indices(&word)
        .any(|(i, _)| !reason[i + word.len()..].starts_with(|c: char| c.is_ascii_digit()))
}

/// Clears poisoned step `step` of `agent` by `by`; `replica` is the
/// agent's replica file. The `poisoned` alert of a replica alert not yet
/// copied to `fleet.db` is copied first ([`alerts::scan`]), so it can be
/// acknowledged.
///
/// # Errors
///
/// [`SupError::NotPoisoned`]; a resume refused as [`super::command`]'s;
/// [`crate::fleet::definitions::DefError::NoAgent`]; SQLite failures.
pub fn clear_poisoned(
    db: &mut FleetDb,
    replica: &Path,
    agent: &AgentName,
    step: Seq,
    by: &Actor,
) -> Result<Cleared, SupError> {
    known(db, agent)?;
    let found = find(replica, step)?;
    if !found.poisoned.contains(&step) {
        return Err(SupError::NotPoisoned { agent: agent.clone(), step, poisoned: found.poisoned });
    }
    alerts::scan(db, agent, replica)?;
    let name = agent.as_str();
    let note = format!("cleared poisoned step {step}");
    db.transaction(|tx| {
        if found.resume
            && let Some(refusal) = refuse_resume(tx.db(), agent)?
        {
            return Ok(Err(refusal));
        }
        let rows = match found.alert {
            Some(seq) => alert_rows(tx.db(), name, seq)?,
            None => Vec::new(),
        };
        // The rows were read in this transaction: the ack refuses none.
        let acked = match ack_in(tx, &rows, by, &note)? {
            Ok(acked) => acked,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let resumed = if found.resume {
            let reason = by_actor(by, &note);
            Some(queue_by(tx, name, RESUME, (BY_OPERATOR, by), &reason)?)
        } else {
            None
        };
        Ok(Ok(Cleared { resumed, acked }))
    })?
}

/// The `alert` rows of `agent` copied from its replica's `alert_raised`
/// `seq`.
fn alert_rows(db: &Connection, agent: &str, seq: Seq) -> Result<Vec<Seq>> {
    let mut stmt = db.prepare_cached(
        "SELECT seq FROM fleet_events WHERE kind = 'alert' AND agent = ?1
         AND json_extract(payload, '$.seq') = ?2 ORDER BY seq",
    )?;
    let rows = stmt.query_map(params![agent, i64_of(seq)], |r| r.get::<_, i64>(0))?;
    Ok(rows.map(|r| r.map(seq_of)).collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_names_a_step_by_its_whole_number() {
        assert!(names_step("model step 4: not run: this call crashed agentd 3 times", Seq(4)));
        assert!(names_step("model step 4 was refused", Seq(4)));
        assert!(names_step("step 4", Seq(4)));
        assert!(!names_step("model step 41: x", Seq(4)));
        assert!(!names_step("model step 14: x", Seq(4)));
        assert!(!names_step("budget", Seq(4)));
    }
}
