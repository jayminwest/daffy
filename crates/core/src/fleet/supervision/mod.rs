//! Supervision (`fleetd/supervision.md`): the kill switch, holds, the
//! commands fleetd sends to agentd, each agent's status and the alerts to
//! the operator. fleetd's `supervision` feature owns the IO: the control
//! long-poll, the exe.dev probes and the `notify` push.
//!
//! - [`kill`], [`unkill`], [`hold`], [`release`]: the operator's switches,
//!   by `daffy fleet` ([`Actor::Operator`]) or the dashboard
//!   ([`Actor::Dashboard`]). Each appends its event, then sets the state and
//!   queues the commands, in one transaction (invariant 1).
//! - [`queue`], [`pending`], [`ack`]: the `commands` table. Each op sets a
//!   state, so a command applied twice is safe.
//! - [`operator`]: the operator's own commands (`by = operator`), and the
//!   kill of one agent ([`stop`], [`start`]: the `stops` table).
//! - [`poisoned`]: clear a poisoned step (resume and ack).
//! - [`status`]: the status table, pure ([`status::Inputs`]).
//! - [`children`]: each child of an agent and its status (M7).
//! - [`alerts`]: replica alerts into `alert` rows, and the push cursor with
//!   `supervision.alert_quiet`: one live push, one backlog summary, and the
//!   cursor's lag.
//! - [`folding`]: a descendant's budget alert folds into its ancestor's
//!   (daffy-aaf7d5).
//! - [`acks`]: open and acknowledged alerts (`alert_acks`).
//! - [`listing`]: the alert and `proc_push` rows with their delivery
//!   and ack, for `daffy fleet alerts` and the dashboard.

pub mod acks;
pub mod alerts;
pub mod children;
pub mod folding;
pub mod listing;
pub mod operator;
pub mod poisoned;
pub mod status;
#[cfg(test)]
mod tests;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::definitions::{self, DefError};
use super::{Actor, AgentName, CommandQueued, FleetDb, FleetKind, FleetTx, Result, Schema};
use crate::Seq;

pub use operator::{
    AgentStarted, AgentStopped, OperatorOp, SupError, command, command_to, start, stop, stopped,
};
pub use poisoned::{Cleared, clear_poisoned};
pub use status::{Inputs, Status, Unit, Waiting, status};

/// The supervision feature's tables: the push cursor, the last push per
/// agent and code, the agents whose last replica push was refused, and
/// each alert's delivery.
pub const SCHEMA: Schema = Schema {
    feature: "supervision",
    migrations: &[
        // 1: alert pushes and replication refusals.
        "CREATE TABLE alert_cursor (seq INTEGER NOT NULL);
         INSERT INTO alert_cursor (seq) VALUES (0);
         CREATE TABLE alert_pushes (
           agent TEXT    NOT NULL,
           code  TEXT    NOT NULL,
           ts    INTEGER NOT NULL,
           PRIMARY KEY (agent, code)
         );
         CREATE TABLE rejections (
           agent TEXT    PRIMARY KEY,
           code  TEXT    NOT NULL,
           at    INTEGER NOT NULL
         );",
        // 2: each alert row's delivery to notify (`alerts::Delivery`). Rows
        // the pusher handled before it are `done`: pushed or coalesced.
        "CREATE TABLE alert_deliveries (
           seq   INTEGER PRIMARY KEY,
           state TEXT    NOT NULL,
           at    INTEGER NOT NULL,
           tries INTEGER NOT NULL,
           error TEXT
         );
         INSERT INTO alert_deliveries (seq, state, at, tries, error)
           SELECT seq, 'done', ts, 0, NULL FROM fleet_events
           WHERE kind = 'alert' AND seq <= (SELECT seq FROM alert_cursor);",
        // 3: the agents the operator killed (`fleetd/dashboard.md`, "Kill
        // and start") and the acknowledged alerts ("Alerts").
        "CREATE TABLE stops (
           agent  TEXT    PRIMARY KEY,
           since  INTEGER NOT NULL,
           reason TEXT    NOT NULL
         );
         CREATE TABLE alert_acks (
           alert_seq INTEGER PRIMARY KEY,
           at        INTEGER NOT NULL,
           by        TEXT    NOT NULL,
           note      TEXT    NOT NULL DEFAULT ''
         );",
    ],
};

/// A command op (`fleetd/supervision.md`, "Commands to agentd").
pub const PAUSE: &str = "pause";
/// See [`PAUSE`].
pub const RESUME: &str = "resume";
/// See [`PAUSE`]: a compaction request, as `daffy compact`. Only by the
/// operator.
pub const COMPACT: &str = "compact";

/// Who a command is by: the `by` column. fleetd's `pause` and `resume`
/// clear only each other (invariant 4).
pub const BY_FLEETD: &str = "fleetd";
/// See [`BY_FLEETD`]: the operator's, applied as `daffy pause`, `daffy
/// resume` and `daffy compact` (`fleetd/dashboard.md`, "Commands to agentd").
pub const BY_OPERATOR: &str = "operator";

/// Kind `kill_switch_set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KillSwitchSet {
    pub reason: String,
}

impl FleetKind for KillSwitchSet {
    const KIND: &'static str = "kill_switch_set";
    const V: u32 = 1;
}

/// Kind `kill_switch_cleared`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KillSwitchCleared {
    pub reason: String,
}

impl FleetKind for KillSwitchCleared {
    const KIND: &'static str = "kill_switch_cleared";
    const V: u32 = 1;
}

/// Kind `agent_held`; the row's `agent` is the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHeld {
    pub reason: String,
}

impl FleetKind for AgentHeld {
    const KIND: &'static str = "agent_held";
    const V: u32 = 1;
}

/// Kind `agent_released`; the row's `agent` is the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentReleased {
    pub reason: String,
}

impl FleetKind for AgentReleased {
    const KIND: &'static str = "agent_released";
    const V: u32 = 1;
}

/// Kind `command_applied`: agentd acked command `id`; `seq` is the agent
/// seq of its effect (or the agent's last seq when none was needed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandApplied {
    pub id: u64,
    pub op: String,
    pub seq: Seq,
}

impl FleetKind for CommandApplied {
    const KIND: &'static str = "command_applied";
    const V: u32 = 1;
}

/// One command for agentd: the `GET /v1/control` items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub id: u64,
    /// The agent or subagent path it is for. A subagent's agentd applies
    /// only its own; a fleetd before the field sends none.
    #[serde(default)]
    pub agent: Option<String>,
    /// [`PAUSE`], [`RESUME`] or [`COMPACT`].
    pub op: String,
    /// [`BY_FLEETD`] or [`BY_OPERATOR`]; a fleetd before the column sends
    /// none: its commands are fleetd's.
    #[serde(default = "by_fleetd")]
    pub by: String,
    pub reason: String,
}

fn by_fleetd() -> String {
    BY_FLEETD.to_owned()
}

fn i64_of(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Queues fleetd's command `op` for `agent` with its `command_queued`,
/// in `tx`.
///
/// # Errors
///
/// SQLite failures.
pub fn queue(tx: &mut FleetTx<'_>, agent: &str, op: &str, reason: &str) -> Result<u64> {
    queue_by(tx, agent, op, (BY_FLEETD, &Actor::Fleetd), reason)
}

/// As [`queue`], by `by` ([`BY_FLEETD`] or [`BY_OPERATOR`]); `actor` is
/// the `command_queued` row's.
fn queue_by(
    tx: &mut FleetTx<'_>,
    agent: &str,
    op: &str,
    (by, actor): (&str, &Actor),
    reason: &str,
) -> Result<u64> {
    tx.db().execute(
        "INSERT INTO commands (agent, op, by, reason, queued) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![agent, op, by, reason, tx.now().as_millis()],
    )?;
    let id = u64::try_from(tx.db().last_insert_rowid()).unwrap_or(0);
    let queued = CommandQueued { id, op: op.into(), reason: reason.into() };
    tx.append(actor, Some(agent), &queued)?;
    Ok(id)
}

/// `agent`'s commands with `id > after` that agentd has not acked, oldest
/// first. A command acked once is never sent again.
///
/// # Errors
///
/// SQLite failures.
pub fn pending(db: &Connection, agent: &str, after: u64) -> Result<Vec<Command>> {
    let mut stmt = db.prepare_cached(
        "SELECT id, op, by, reason FROM commands
         WHERE agent = ?1 AND id > ?2 AND applied IS NULL ORDER BY id",
    )?;
    let rows = stmt.query_map(params![agent, i64_of(after)], |r| {
        Ok(Command {
            id: u64::try_from(r.get::<_, i64>(0)?).unwrap_or(0),
            agent: Some(agent.to_owned()),
            op: r.get(1)?,
            by: r.get(2)?,
            reason: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// agentd applied command `id` of `agent`, with effect `seq`: sets
/// `applied` and appends `command_applied`. A second ack changes nothing.
/// `false` when `agent` has no command `id`.
///
/// # Errors
///
/// SQLite failures.
pub fn ack(db: &mut FleetDb, agent: &str, id: u64, seq: Seq) -> Result<bool> {
    db.transaction(|tx| {
        let found: Option<(String, Option<i64>)> = tx
            .db()
            .query_row(
                "SELECT op, applied FROM commands WHERE id = ?1 AND agent = ?2",
                params![i64_of(id), agent],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((op, applied)) = found else { return Ok(false) };
        if applied.is_none() {
            tx.append(&Actor::Agent(name(agent)?), Some(agent), &CommandApplied { id, op, seq })?;
            tx.db().execute(
                "UPDATE commands SET applied = ?2 WHERE id = ?1",
                params![i64_of(id), tx.now().as_millis()],
            )?;
        }
        Ok(true)
    })
}

fn name(agent: &str) -> Result<AgentName> {
    // A subagent's path acts as its VM's agent: an `Actor` is an agent.
    let root = agent.split('/').next().unwrap_or_default();
    AgentName::parse(root)
        .map_err(|e| super::FleetError::Storage { detail: format!("command agent: {e}") })
}

/// Whether the kill switch is on.
///
/// # Errors
///
/// SQLite failures.
pub fn kill_switch(db: &Connection) -> Result<bool> {
    let on: i64 = db.query_row("SELECT kill_switch FROM fleet_state", [], |r| r.get(0))?;
    Ok(on != 0)
}

/// `agent`'s hold reason, if the operator holds it.
///
/// # Errors
///
/// SQLite failures.
pub fn held(db: &Connection, agent: &str) -> Result<Option<String>> {
    Ok(db
        .query_row("SELECT reason FROM holds WHERE agent = ?1", [agent], |r| r.get(0))
        .optional()?)
}

/// Every VM's agent in `agents`, by name: not the subagents, which show
/// under their parent ("Child status").
///
/// # Errors
///
/// SQLite failures.
pub fn agents(db: &Connection) -> Result<Vec<String>> {
    let mut stmt =
        db.prepare_cached("SELECT name FROM agents WHERE parent IS NULL ORDER BY name")?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// `daffy fleet kill`: `kill_switch_set` by `by`, the switch on, and a
/// `pause` to every agent. `false` when it was on already: nothing is
/// written.
///
/// # Errors
///
/// SQLite failures.
pub fn kill(db: &mut FleetDb, by: &Actor, reason: &str) -> Result<bool> {
    db.transaction(|tx| {
        if kill_switch(tx.db())? {
            return Ok(false);
        }
        tx.append(by, None, &KillSwitchSet { reason: reason.into() })?;
        tx.db().execute("UPDATE fleet_state SET kill_switch = 1", [])?;
        for agent in agents(tx.db())? {
            queue(tx, &agent, PAUSE, &format!("kill switch: {reason}"))?;
        }
        Ok(true)
    })
}

/// `daffy fleet unkill`: `kill_switch_cleared` by `by`, the switch off,
/// and a `resume` to every agent the operator does not hold. agentd
/// resumes only a pause by fleetd (invariant 4). `false` when it was off
/// already.
///
/// # Errors
///
/// SQLite failures.
pub fn unkill(db: &mut FleetDb, by: &Actor, reason: &str) -> Result<bool> {
    db.transaction(|tx| {
        if !kill_switch(tx.db())? {
            return Ok(false);
        }
        tx.append(by, None, &KillSwitchCleared { reason: reason.into() })?;
        tx.db().execute("UPDATE fleet_state SET kill_switch = 0", [])?;
        for agent in agents(tx.db())? {
            if held(tx.db(), &agent)?.is_none() {
                queue(tx, &agent, RESUME, "kill switch cleared")?;
            }
        }
        Ok(true)
    })
}

/// `daffy fleet hold`: `agent_held` by `by`, the `holds` row and a
/// `pause`. `false` when the agent is held already.
///
/// # Errors
///
/// [`DefError::NoAgent`]; SQLite failures.
pub fn hold(
    db: &mut FleetDb,
    agent: &AgentName,
    by: &Actor,
    reason: &str,
) -> Result<bool, DefError> {
    known(db, agent)?;
    Ok(db.transaction(|tx| operator::hold_in(tx, agent.as_str(), by, reason))?)
}

/// Rows of `agents` are never deleted, so a check before the transaction
/// still holds in it.
pub(super) fn known(db: &FleetDb, agent: &AgentName) -> Result<(), DefError> {
    if definitions::is_agent(db.db(), agent)? {
        Ok(())
    } else {
        Err(DefError::NoAgent { agent: agent.into() })
    }
}

/// `daffy fleet release`: `agent_released` by `by`, no `holds` row, and a
/// `resume` unless the kill switch is on. `false` when it was not held.
///
/// # Errors
///
/// [`DefError::NoAgent`]; SQLite failures.
pub fn release(
    db: &mut FleetDb,
    agent: &AgentName,
    by: &Actor,
    reason: &str,
) -> Result<bool, DefError> {
    known(db, agent)?;
    Ok(db.transaction(|tx| operator::release_in(tx, agent.as_str(), by, reason))?)
}

/// Replication refused `agent`'s last push with `code` (not `behind`):
/// status `rejected` until a push is accepted.
///
/// # Errors
///
/// SQLite failures.
pub fn rejected(db: &mut FleetDb, agent: &str, code: &str, at: crate::Timestamp) -> Result<()> {
    db.db().execute(
        "INSERT INTO rejections (agent, code, at) VALUES (?1, ?2, ?3)
         ON CONFLICT(agent) DO UPDATE SET code = excluded.code, at = excluded.at",
        params![agent, code, at.as_millis()],
    )?;
    Ok(())
}

/// Replication accepted a push of `agent`: it is not `rejected`.
///
/// # Errors
///
/// SQLite failures.
pub fn accepted(db: &mut FleetDb, agent: &str) -> Result<()> {
    db.db().execute("DELETE FROM rejections WHERE agent = ?1", [agent])?;
    Ok(())
}

/// The code of `agent`'s last refused push, while it has no accepted one.
///
/// # Errors
///
/// SQLite failures.
pub fn rejection(db: &Connection, agent: &str) -> Result<Option<String>> {
    Ok(db
        .query_row("SELECT code FROM rejections WHERE agent = ?1", [agent], |r| r.get(0))
        .optional()?)
}
