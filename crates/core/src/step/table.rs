//! The `steps` projection (`core/log.md`, "Projection tables"): which steps
//! are in flight and the attempts of each. One row per step. `step_started`
//! sets the row's attempt and policy (a rerun is a new `step_started` of the
//! same `step_id`), `step_completed` sets its outcome, and `step_poisoned`
//! marks it. Recovery reads [`in_flight`].

use rusqlite::{Connection, Row, params};

use crate::Seq;
use crate::log::payloads::{EffectPolicy, StepKind};
use crate::log::{Event, EventKind, LogError, Projection, Result, Store};

/// The table's name.
pub const TABLE: &str = "steps";

/// The `steps` projection. Register it with [`Store::add_projection`].
#[derive(Debug, Default, Clone, Copy)]
pub struct StepsTable;

/// One in-flight step: a `step_started` with no `step_completed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InFlight {
    pub step_id: Seq,
    /// The seq of the step's last `step_started`: its input and kind.
    pub started_seq: Seq,
    /// The tool name; `None` for a model step.
    pub tool: Option<String>,
    /// The policy that `step_started` stored. Recovery uses it, not the
    /// policy of the current binary.
    pub policy: EffectPolicy,
    /// The attempt of the last `step_started`: attempts that ended in a crash.
    pub attempt: u32,
}

fn name<T: serde::Serialize>(v: &T) -> Result<String> {
    Ok(serde_json::to_value(v)?.as_str().unwrap_or_default().to_owned())
}

fn seq(n: Seq) -> Result<i64> {
    i64::try_from(n.get())
        .map_err(|_| LogError::Storage { detail: format!("seq {n} is out of range") })
}

impl Projection for StepsTable {
    fn name(&self) -> &'static str {
        TABLE
    }

    fn version(&self) -> u32 {
        1
    }

    fn tables(&self) -> &'static [&'static str] {
        &[TABLE]
    }

    fn schema(&self) -> &'static str {
        "CREATE TABLE steps (
  step_id       INTEGER PRIMARY KEY,
  started_seq   INTEGER NOT NULL,
  tool          TEXT,
  policy        TEXT    NOT NULL,
  attempt       INTEGER NOT NULL,
  outcome       TEXT,
  completed_seq INTEGER,
  poisoned      INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX steps_in_flight ON steps (step_id) WHERE completed_seq IS NULL;"
    }

    fn apply(&self, db: &Connection, event: &Event) -> Result<()> {
        let Some(step_id) = event.step_id else { return Ok(()) };
        let (id, at) = (seq(step_id)?, seq(event.seq)?);
        match &event.kind {
            EventKind::StepStarted(s) => {
                let tool = match &s.kind {
                    StepKind::Model => None,
                    StepKind::Tool { name, .. } => Some(name.as_str()),
                };
                db.prepare_cached(
                    "INSERT INTO steps (step_id, started_seq, tool, policy, attempt)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT (step_id) DO UPDATE SET
                       started_seq = excluded.started_seq, policy = excluded.policy,
                       attempt = excluded.attempt",
                )?
                .execute(params![id, at, tool, name(&s.policy)?, s.attempt])?;
            }
            EventKind::StepCompleted(c) => {
                db.prepare_cached(
                    "UPDATE steps SET outcome = ?2, completed_seq = ?3 WHERE step_id = ?1",
                )?
                .execute(params![id, name(&c.outcome)?, at])?;
            }
            EventKind::StepPoisoned(_) => {
                db.prepare_cached("UPDATE steps SET poisoned = 1 WHERE step_id = ?1")?
                    .execute([id])?;
            }
            _ => {}
        }
        Ok(())
    }
}

fn decode(r: &Row<'_>) -> rusqlite::Result<(i64, i64, Option<String>, String, u32)> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
}

fn parse<T: serde::de::DeserializeOwned>(text: &str) -> Result<T> {
    Ok(serde_json::from_value(serde_json::Value::String(text.to_owned()))?)
}

/// Steps with no `step_completed`, in `step_id` order (`core/log.md`,
/// `in_flight`). Reads the `steps` table, so [`StepsTable`] must be
/// registered.
///
/// # Errors
///
/// SQLite failures, for example when the table does not exist.
pub fn in_flight(store: &Store) -> Result<Vec<InFlight>> {
    let mut stmt = store.db().prepare_cached(
        "SELECT step_id, started_seq, tool, policy, attempt FROM steps
         WHERE completed_seq IS NULL ORDER BY step_id",
    )?;
    let rows = stmt.query_map([], decode)?.collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(id, started, tool, policy, attempt)| {
            Ok(InFlight {
                step_id: Seq(u64::try_from(id).unwrap_or(0)),
                started_seq: Seq(u64::try_from(started).unwrap_or(0)),
                tool,
                policy: parse(&policy)?,
                attempt,
            })
        })
        .collect()
}
