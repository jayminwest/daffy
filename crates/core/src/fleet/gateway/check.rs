//! Checks 2, 4 and 5 of `fleetd/gateway.md`, "Call". Check 1 (the
//! caller) is fleetd's header layer and the `agents` table; the wait of
//! check 2 is fleetd's: it calls [`logged`] until the replica has the call.

use rusqlite::{Connection, OptionalExtension, params};

use crate::Seq;
use crate::codemode::gateway::Call;
use crate::log::payloads::StepKind;
use crate::log::{EventKind, read_on};
use crate::proxy::{Code, Refusal, Stop, held};

/// The tool whose steps hold gateway calls.
const CODEMODE: &str = "codemode";

/// What check 2 found in the replica.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Logged {
    /// The call's `gateway_call_started` matches, in an open `codemode`
    /// step. `epoch` is the replica's, for the key.
    Yes { epoch: u64 },
    /// No `gateway_call_started` for the call yet: fleetd polls again
    /// until `proxy.replica_wait`, then answers [`Missing::stop`].
    NotYet(Missing),
}

/// A call with no `gateway_call_started` in the replica.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    /// The replica is behind what agentd last reported, or does not have
    /// the step yet: replication may still bring the event.
    pub behind: bool,
    pub text: String,
}

impl Missing {
    /// The answer when the wait is over: behind → 503 ([`Stop::Failed`]),
    /// which agentd retries; caught up → refuse `not_logged`.
    #[must_use]
    pub fn stop(self) -> Stop {
        if self.behind {
            Stop::Failed(self.text)
        } else {
            Stop::Refused(Refusal::new(Code::NotLogged, self.text))
        }
    }
}

fn refuse<T>(code: Code, text: impl std::fmt::Display) -> Result<T, Stop> {
    Err(Stop::Refused(Refusal::new(code, text)))
}

fn param(s: Seq) -> i64 {
    i64::try_from(s.get()).unwrap_or(i64::MAX)
}

fn one(replica: &Connection, seq: i64) -> Result<Option<EventKind>, Stop> {
    Ok(read_on(replica, seq, seq)?.pop().map(|e| e.kind))
}

/// Check 2 for call `n` of step `step` of `agent` with body `call`, on its
/// replica: the replicated `gateway_call_started` of `(step, n)` has the
/// body's `tool` and `args_hash`, and its step is an open `codemode` step.
///
/// # Errors
///
/// [`Stop::Refused`] `not_logged` on a mismatch or no open `codemode`
/// step; [`Stop::Failed`] when the replica cannot be read.
pub fn logged(
    replica: &Connection,
    agent: &str,
    step: Seq,
    n: u32,
    call: &Call,
) -> Result<Logged, Stop> {
    let (epoch, upto, reported): (i64, i64, i64) =
        replica.query_row("SELECT epoch, replicated_seq, agent_seq FROM replica", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    let mut stmt = replica.prepare_cached(
        "SELECT seq FROM events WHERE kind = 'gateway_call_started' AND step_id = ?1 AND seq <= ?2
         ORDER BY seq",
    )?;
    let seqs: Vec<i64> = stmt
        .query_map(params![param(step), upto], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut found = None;
    for seq in seqs {
        if let Some(EventKind::GatewayCallStarted(s)) = one(replica, seq)?
            && s.n == n
        {
            found = Some(s);
            break;
        }
    }
    let Some(started) = found else {
        return Ok(Logged::NotYet(Missing {
            behind: reported > upto || upto < param(step),
            text: format!(
                "agent {agent}'s replica has no gateway_call_started for call {n} of step {step} (replicated to seq {upto}). Only a call that agentd logged goes to a backend; if agentd sent it, report this as a bug"
            ),
        }));
    };
    let hash = call.args_hash();
    if started.tool != call.tool || started.args_hash != hash {
        return refuse(
            Code::NotLogged,
            format!(
                "call {n} of step {step} of agent {agent} is logged as {} with args_hash {} in its replica, not {} with {hash}. Only the call agentd logged goes to a backend; if agentd sent it, report this as a bug",
                started.tool, started.args_hash, call.tool
            ),
        );
    }
    let codemode = matches!(
        one(replica, param(step))?,
        Some(EventKind::StepStarted(s)) if matches!(&s.kind, StepKind::Tool { name, .. } if name == CODEMODE)
    );
    let completed: Option<i64> = replica
        .query_row(
            "SELECT seq FROM events WHERE kind = 'step_completed' AND step_id = ?1 AND seq <= ?2",
            params![param(step), upto],
            |r| r.get(0),
        )
        .optional()?;
    if !codemode || completed.is_some() {
        return refuse(
            Code::NotLogged,
            format!(
                "step {step} of agent {agent} is not an open codemode step in its replica. agentd and fleetd disagree: report this as a bug"
            ),
        );
    }
    Ok(Logged::Yes { epoch: u64::try_from(epoch).unwrap_or(0) })
}

/// Checks 4 and 5: the kill switch is off and the operator has not held
/// `agent` (a caller's path) or any ancestor of it.
///
/// # Errors
///
/// [`Stop::Refused`] `kill_switch` or `agent_stopped`; [`Stop::Failed`].
pub fn gate(db: &Connection, agent: &str) -> Result<(), Stop> {
    kill_switch(db)?;
    held(db, agent)
}

/// Check 4 alone: a procedure run's gate. A run is cancelled, not held
/// (`fleetd/procedures.md`, "Model proxy and gateway").
///
/// # Errors
///
/// [`Stop::Refused`] `kill_switch`; [`Stop::Failed`].
pub fn kill_switch(db: &Connection) -> Result<(), Stop> {
    let kill: i64 = db.query_row("SELECT kill_switch FROM fleet_state", [], |r| r.get(0))?;
    if kill != 0 {
        return refuse(
            Code::KillSwitch,
            "the fleet kill switch is on: no tool call runs. Clear it with daffy fleet unkill",
        );
    }
    Ok(())
}
