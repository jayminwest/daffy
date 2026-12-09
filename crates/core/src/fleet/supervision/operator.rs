//! The operator's commands to one agent and the kill of one agent
//! (`fleetd/dashboard.md`, "Commands to agentd" and "Kill and start").
//!
//! - [`command`]: a `pause`, `resume` or `compact` by `operator`. agentd
//!   applies it as `daffy pause`, `daffy resume` or `daffy compact`. A
//!   resume never runs while the kill switch is on, or while the agent is
//!   held or stopped (invariant 7), and a compact never while it is
//!   paused: [`SupError`] names the cause and its action.
//! - [`command_to`]: [`command`] for the VM's agent or a running subagent
//!   of it, by path (daffy-acac): the subagent's agentd polls for it.
//! - [`stop`], [`start`]: the `stops` table. A stop is also a hold, so a
//!   reboot that starts agentd again leaves the agent paused and its model
//!   calls refused. fleetd stops and starts agentd itself (`systemctl`
//!   through `daffy-exe-api`); these functions are the rows.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::status::replica_view;
use super::{
    AgentHeld, AgentReleased, BY_OPERATOR, COMPACT, PAUSE, RESUME, held, kill_switch, known, queue,
    queue_by,
};
use crate::Seq;
use crate::children::{ChildPath, Kind};
use crate::fleet::definitions::DefError;
use crate::fleet::{Actor, AgentName, FleetDb, FleetError, FleetKind, FleetTx, Result};

/// Why a supervision change was refused. Each has a stable
/// [`code`](SupError::code) and a [`hint`](SupError::hint).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SupError {
    /// A resume by the operator while the kill switch is on.
    #[error("the kill switch is on")]
    KillSwitch,
    /// A resume by the operator of a held agent.
    #[error("{agent} is held: {reason}")]
    Held { agent: AgentName, reason: String },
    /// A resume by the operator of a stopped agent.
    #[error("{agent} is stopped: {reason}")]
    Stopped { agent: AgentName, reason: String },
    /// A compact by the operator of a paused agent or subagent.
    #[error("{agent} is paused")]
    Paused { agent: String },
    /// A command to a subagent that ended or that its parent never
    /// started: the text, and the VM's agent.
    #[error("{text}")]
    NoChild { text: String, agent: AgentName },
    /// A command to a subsession: it takes none.
    #[error("{path} is a subsession: it takes no command, only its task")]
    Subsession { path: String },
    /// An ack of a seq that is not an `alert` row.
    #[error("no alert {seq}")]
    NoAlert { seq: u64 },
    /// A clear of a step that the replica has no `step_poisoned` for.
    #[error("step {step} of {agent} is not poisoned. Poisoned steps: {}.", list(poisoned))]
    NotPoisoned { agent: AgentName, step: Seq, poisoned: Vec<Seq> },
    /// No such agent, or the DB failed.
    #[error(transparent)]
    Def(#[from] DefError),
}

impl From<FleetError> for SupError {
    fn from(e: FleetError) -> Self {
        Self::Def(e.into())
    }
}

impl From<rusqlite::Error> for SupError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Def(e.into())
    }
}

impl SupError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::KillSwitch | Self::Held { .. } | Self::Stopped { .. } | Self::Paused { .. } => {
                "conflict"
            }
            Self::NoAlert { .. } | Self::NotPoisoned { .. } | Self::NoChild { .. } => "not_found",
            Self::Subsession { .. } => "invalid",
            Self::Def(e) => e.code(),
        }
    }

    /// What the operator can do about it.
    #[must_use]
    pub fn hint(&self) -> Option<String> {
        Some(match self {
            Self::KillSwitch => "turn it off first with 'daffy fleet unkill'".into(),
            Self::Held { agent, .. } => {
                format!("release it first with 'daffy fleet release {agent}'")
            }
            Self::Stopped { agent, .. } => {
                format!("start it first with 'daffy fleet start {agent}'")
            }
            Self::Paused { agent } => {
                format!("resume {agent} first: agentd compacts only while it runs")
            }
            Self::NoAlert { .. } => "run 'daffy fleet alerts --open' for the open alerts".into(),
            Self::NotPoisoned { .. } => "clear one of the poisoned steps".into(),
            Self::NoChild { agent, .. } => format!("see 'daffy fleet children {agent}'"),
            Self::Subsession { .. } => "command its parent: its pause freezes it".into(),
            Self::Def(e) => return e.hint(),
        })
    }
}

/// `1, 4`, or `none`.
fn list(seqs: &[Seq]) -> String {
    if seqs.is_empty() {
        return "none".into();
    }
    seqs.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
}

/// A command the operator sends to one agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatorOp {
    Pause,
    Resume,
    Compact,
}

impl OperatorOp {
    /// The `commands.op` value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pause => PAUSE,
            Self::Resume => RESUME,
            Self::Compact => COMPACT,
        }
    }

    /// The op of a `commands.op` value; `None` for any other text.
    #[must_use]
    pub fn parse(op: &str) -> Option<Self> {
        Some(match op {
            PAUSE => Self::Pause,
            RESUME => Self::Resume,
            COMPACT => Self::Compact,
            _ => return None,
        })
    }
}

/// Kind `agent_stopped`: the operator killed the row's agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStopped {
    pub reason: String,
}

impl FleetKind for AgentStopped {
    const KIND: &'static str = "agent_stopped";
    const V: u32 = 1;
}

/// Kind `agent_started`: the operator started the row's agent again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStarted {
    pub reason: String,
}

impl FleetKind for AgentStarted {
    const KIND: &'static str = "agent_started";
    const V: u32 = 1;
}

/// Queues `op` by `operator` for `agent`; `actor` is who asked. The
/// command's reason starts with the actor (`dashboard:me@example.com:
/// waiting on review`), so the agent's log shows who paused it. `replica`
/// is the agent's replica file: a compact reads its pause there. Returns
/// the command's id.
///
/// # Errors
///
/// A resume: [`SupError::KillSwitch`], [`SupError::Stopped`],
/// [`SupError::Held`]. A compact: [`SupError::Paused`].
/// [`DefError::NoAgent`]; SQLite failures.
pub fn command(
    db: &mut FleetDb,
    replica: &Path,
    agent: &AgentName,
    op: OperatorOp,
    actor: &Actor,
    reason: &str,
) -> Result<u64, SupError> {
    known(db, agent)?;
    queue_operator(db, replica, &ChildPath::from(agent), (op, actor), reason)
}

/// [`command`] for `path`: the VM's agent, or a subagent of it that its
/// parent's replica under fleetd's data directory `data` shows running
/// (`fleetd/supervision.md`, "Commands to agentd"). The subagent's own
/// agentd polls for it. The resume check is the agent's; a compact reads
/// the pause in the subagent's replica.
///
/// # Errors
///
/// As [`command`]; [`SupError::NoChild`] for a subagent that ended or
/// never started, [`SupError::Subsession`] for a subsession's path.
pub fn command_to(
    db: &mut FleetDb,
    data: &Path,
    path: &ChildPath,
    op: OperatorOp,
    actor: &Actor,
    reason: &str,
) -> Result<u64, SupError> {
    let root = path.root();
    let replica = crate::replica::file(data, &path.to_string());
    match path.kind() {
        Kind::Agent => return command(db, &replica, root, op, actor, reason),
        Kind::Subsession => return Err(SupError::Subsession { path: path.to_string() }),
        Kind::Subagent => {}
    }
    known(db, root)?;
    let parent = super::children::read(&crate::replica::file(data, root.as_str()))?;
    let name = path.subagent_name().unwrap_or_default();
    let text = match parent.subagents.iter().find(|a| a.name == name) {
        Some(a) if a.ended_at.is_none() => None,
        Some(_) => Some(format!("{path} ended")),
        None => Some(format!("{root} has no subagent {name}")),
    };
    if let Some(text) = text {
        return Err(SupError::NoChild { text, agent: root.clone() });
    }
    queue_operator(db, &replica, path, (op, actor), reason)
}

/// Queues the operator's `op` for `path` (known to be the VM's agent or a
/// running subagent of it) unless a compact finds `replica` paused or a
/// resume is refused for the VM's agent.
fn queue_operator(
    db: &mut FleetDb,
    replica: &Path,
    path: &ChildPath,
    (op, actor): (OperatorOp, &Actor),
    reason: &str,
) -> Result<u64, SupError> {
    if op == OperatorOp::Compact && replica_view(replica)?.paused {
        return Err(SupError::Paused { agent: path.to_string() });
    }
    let (name, root) = (path.to_string(), path.root());
    let reason = by_actor(actor, reason);
    db.transaction(|tx| {
        if op == OperatorOp::Resume
            && let Some(refusal) = refuse_resume(tx.db(), root)?
        {
            return Ok(Err(refusal));
        }
        queue_by(tx, &name, op.as_str(), (BY_OPERATOR, actor), &reason).map(Ok)
    })?
}

/// An operator command's reason: the actor, then `reason` if any.
pub(super) fn by_actor(actor: &Actor, reason: &str) -> String {
    match reason.trim() {
        "" => actor.to_string(),
        r => format!("{actor}: {r}"),
    }
}

/// Why a resume by the operator may not run now (invariant 7), if so.
pub(super) fn refuse_resume(db: &Connection, agent: &AgentName) -> Result<Option<SupError>> {
    if kill_switch(db)? {
        return Ok(Some(SupError::KillSwitch));
    }
    if let Some(reason) = stopped(db, agent.as_str())? {
        return Ok(Some(SupError::Stopped { agent: agent.clone(), reason }));
    }
    Ok(held(db, agent.as_str())?.map(|reason| SupError::Held { agent: agent.clone(), reason }))
}

/// `agent`'s stop reason, while the operator has it stopped.
///
/// # Errors
///
/// SQLite failures.
pub fn stopped(db: &Connection, agent: &str) -> Result<Option<String>> {
    Ok(db
        .query_row("SELECT reason FROM stops WHERE agent = ?1", [agent], |r| r.get(0))
        .optional()?)
}

/// Kill agent, the rows: a hold (unless held already: `agent_held`, the
/// `holds` row and a `pause`), then `agent_stopped` and the `stops` row.
/// `false` when it is stopped already: nothing is written.
///
/// # Errors
///
/// [`DefError::NoAgent`]; SQLite failures.
pub fn stop(
    db: &mut FleetDb,
    agent: &AgentName,
    by: &Actor,
    reason: &str,
) -> Result<bool, SupError> {
    known(db, agent)?;
    let name = agent.as_str();
    Ok(db.transaction(|tx| {
        if stopped(tx.db(), name)?.is_some() {
            return Ok(false);
        }
        hold_in(tx, name, by, reason)?;
        tx.append(by, Some(name), &AgentStopped { reason: reason.into() })?;
        tx.db().execute(
            "INSERT INTO stops (agent, since, reason) VALUES (?1, ?2, ?3)",
            params![name, tx.now().as_millis(), reason],
        )?;
        Ok(true)
    })?)
}

/// Start agent, the rows, once agentd runs again: `agent_started`, no
/// `stops` row, then the release (`agent_released`, no `holds` row, and a
/// `resume` unless the kill switch is on). `false` when it is not stopped:
/// nothing is written.
///
/// # Errors
///
/// [`DefError::NoAgent`]; SQLite failures.
pub fn start(
    db: &mut FleetDb,
    agent: &AgentName,
    by: &Actor,
    reason: &str,
) -> Result<bool, SupError> {
    known(db, agent)?;
    let name = agent.as_str();
    Ok(db.transaction(|tx| {
        if stopped(tx.db(), name)?.is_none() {
            return Ok(false);
        }
        tx.append(by, Some(name), &AgentStarted { reason: reason.into() })?;
        tx.db().execute("DELETE FROM stops WHERE agent = ?1", [name])?;
        release_in(tx, name, by, reason)?;
        Ok(true)
    })?)
}

/// `agent_held`, the `holds` row and a `pause`, in `tx`. `false` when the
/// agent is held already.
pub(super) fn hold_in(tx: &mut FleetTx<'_>, agent: &str, by: &Actor, reason: &str) -> Result<bool> {
    if held(tx.db(), agent)?.is_some() {
        return Ok(false);
    }
    tx.append(by, Some(agent), &AgentHeld { reason: reason.into() })?;
    tx.db().execute(
        "INSERT INTO holds (agent, since, reason) VALUES (?1, ?2, ?3)",
        params![agent, tx.now().as_millis(), reason],
    )?;
    queue(tx, agent, PAUSE, &format!("held: {reason}"))?;
    Ok(true)
}

/// `agent_released`, no `holds` row, and a `resume` unless the kill switch
/// is on, in `tx`. `false` when the agent is not held.
pub(super) fn release_in(
    tx: &mut FleetTx<'_>,
    agent: &str,
    by: &Actor,
    reason: &str,
) -> Result<bool> {
    if held(tx.db(), agent)?.is_none() {
        return Ok(false);
    }
    tx.append(by, Some(agent), &AgentReleased { reason: reason.into() })?;
    tx.db().execute("DELETE FROM holds WHERE agent = ?1", [agent])?;
    if !kill_switch(tx.db())? {
        queue(tx, agent, RESUME, "released")?;
    }
    Ok(true)
}
