//! The inbound queue (`fleetd/slack.md`, "Inbound queue"): items that fleetd
//! received for an agent and that the agent has not acked. Family-generic:
//! Slack is the first family, and a later adapter that receives through
//! fleetd uses the same table, endpoints and wire types.
//!
//! ```text
//! GET  /v1/inbound?wait=<seconds>   → 200 Batch | 204
//! POST /v1/inbound/ack Ack          → 200
//! ```
//!
//! A row is deleted only by its agent's ack (invariant 4), so a message
//! text is in `fleet.db` only until the agent has it in its log. The table
//! is in the Slack feature's schema ([`crate::slack::tables::SCHEMA`]).

use std::collections::BTreeMap;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Result;
use crate::Timestamp;

/// The most items one poll gets.
pub const MAX_ITEMS: u32 = 100;

/// One queued item: `{id, family, event}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: i64,
    pub family: String,
    /// The medium's event, as it came, plus what fleetd decided
    /// (Slack: `addressed`).
    pub event: Value,
}

/// A poll's answer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Batch {
    pub items: Vec<Item>,
    /// Each registered bot's user id → its agent's name.
    #[serde(default)]
    pub agents: BTreeMap<String, String>,
}

/// The body of `POST /v1/inbound/ack`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ack {
    pub ids: Vec<i64>,
}

/// Queues `event` for `agent`. Call it in the transaction that decided it.
///
/// # Errors
///
/// SQLite and encoding failures.
pub fn enqueue(
    db: &Connection,
    agent: &str,
    family: &str,
    event: &Value,
    now: Timestamp,
) -> Result<i64> {
    db.execute(
        "INSERT INTO inbound (agent, family, item, received) VALUES (?1, ?2, ?3, ?4)",
        params![agent, family, serde_json::to_string(event)?, now.as_millis()],
    )?;
    Ok(db.last_insert_rowid())
}

/// `agent`'s items, oldest first, at most `limit`.
///
/// # Errors
///
/// SQLite failures, and a row that is not JSON.
pub fn pending(db: &Connection, agent: &str, limit: u32) -> Result<Vec<Item>> {
    let mut stmt = db.prepare_cached(
        "SELECT id, family, item FROM inbound WHERE agent = ?1 ORDER BY id LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![agent, limit], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, family, item) = row?;
        out.push(Item { id, family, event: serde_json::from_str(&item)? });
    }
    Ok(out)
}

/// Deletes `agent`'s rows in `ids`; ids of other agents or that are gone
/// are ignored, so a repeated ack succeeds. Returns how many it deleted.
///
/// # Errors
///
/// SQLite failures.
pub fn ack(db: &Connection, agent: &str, ids: &[i64]) -> Result<usize> {
    let mut stmt = db.prepare_cached("DELETE FROM inbound WHERE agent = ?1 AND id = ?2")?;
    let mut n = 0;
    for id in ids {
        n += stmt.execute(params![agent, id])?;
    }
    Ok(n)
}

/// How many items wait for `agent`.
///
/// # Errors
///
/// SQLite failures.
pub fn depth(db: &Connection, agent: &str) -> Result<u64> {
    let n: i64 =
        db.query_row("SELECT COUNT(*) FROM inbound WHERE agent = ?1", [agent], |r| r.get(0))?;
    Ok(u64::try_from(n).unwrap_or(0))
}
