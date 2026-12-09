//! A run's paths and the check of its caller (`fleetd/procedures.md`,
//! "Model proxy and gateway"; K7, K8). A pass's VM is caller
//! `Run(run, pass)` (`fleetd/auth.md`, "Caller"); its `x-daffy-agent` is
//! `run-<id>`, the script's own path (its `execute` through the gateway),
//! or `run-<id>/c<n>-<k>`, try `k` of agent call `n` of epoch 1 (its log,
//! its replica, its model and gateway calls); from epoch 2 the call's part
//! starts `e<epoch>-`, so a restart never reuses a log's name. `model_calls.agent` and
//! `gateway_calls.agent` hold that path, so a run's spend is the sum over
//! `run-<id>` and `run-<id>/…` (the roll-up of A10).
//!
//! fleetd decides by the caller, never by the path alone: an agent named
//! `run-7` stays an agent.

use std::fmt;

use rusqlite::{Connection, OptionalExtension, params};

use super::journal::{CallKind, RunId};
use super::runs;
use crate::fleet::{FleetError, Result};
use crate::proxy::{Code, Refusal};

/// The statuses of a run that has ended. Never rename one.
pub const ENDED: [&str; 3] = ["succeeded", "failed", "cancelled"];

/// Whether `name` is a run's name, `run-` and digits: no new agent may
/// have one (`fleetd/definitions.md`, "Save checks"), so a run's paths
/// and an agent's never share a roll-up.
#[must_use]
pub fn is_run_name(name: &str) -> bool {
    name.strip_prefix("run-")
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

/// A path of a run: what a run's request sends as `x-daffy-agent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunPath {
    /// `run-<id>`: the script itself.
    Script(RunId),
    /// `run-<id>/c<n>-<k>` in epoch 1, `run-<id>/e<epoch>-c<n>-<k>` from
    /// epoch 2: try `k` of agent call `n` of the epoch.
    Call { run: RunId, epoch: u32, n: u32, k: u32 },
}

/// A decimal with no sign and no leading zero.
fn number<T: std::str::FromStr + ToString>(s: &str) -> Option<T> {
    let n: T = s.parse().ok()?;
    (s.bytes().all(|b| b.is_ascii_digit()) && n.to_string() == s).then_some(n)
}

impl RunPath {
    /// `raw` if it is a run's path, exactly: no leading zero, no suffix.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let rest = raw.strip_prefix("run-")?;
        let (run, call) = match rest.split_once('/') {
            Some((run, call)) => (run, Some(call)),
            None => (rest, None),
        };
        let run = RunId(number(run)?);
        let Some(call) = call else { return Some(Self::Script(run)) };
        let (epoch, call) = match call.strip_prefix('e') {
            Some(rest) => {
                let (epoch, call) = rest.split_once('-')?;
                (number(epoch).filter(|e| *e >= 2)?, call)
            }
            None => (1, call),
        };
        let (n, k) = call.strip_prefix('c')?.split_once('-')?;
        Some(Self::Call { run, epoch, n: number(n)?, k: number(k)? })
    }

    /// The run of the path.
    #[must_use]
    pub const fn run(&self) -> RunId {
        match self {
            Self::Script(run) | Self::Call { run, .. } => *run,
        }
    }
}

impl fmt::Display for RunPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Script(run) => write!(f, "run-{run}"),
            Self::Call { run, epoch: 1, n, k } => write!(f, "run-{run}/c{n}-{k}"),
            Self::Call { run, epoch, n, k } => write!(f, "run-{run}/e{epoch}-c{n}-{k}"),
        }
    }
}

/// A run's request that passed [`check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCaller {
    /// The verified path: the rows' `agent`.
    pub path: RunPath,
    /// The run's procedure: its grants are `proc:<name>`'s (K8).
    pub procedure: String,
    /// The run's current epoch: the script's gateway key is
    /// `run-<id>/<epoch>/0/<n>`.
    pub epoch: u32,
}

/// Why a run's model or gateway request does not go on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunRefused {
    /// 409 `stale_pass`: the pass is not its run's live current one. Its
    /// runner stops.
    Stale(String),
    /// A refusal: `run_ended`, or `wrong_agent` for a path that is not
    /// one of the run's live paths.
    Refused(Refusal),
}

impl RunRefused {
    /// The code of `stale_pass`. Never rename it.
    pub const STALE: &'static str = "stale_pass";

    fn wrong(text: String) -> Self {
        Self::Refused(Refusal::new(Code::WrongAgent, text))
    }
}

/// The check of caller `Run(run, pass)` with `x-daffy-agent` `raw` (`None`:
/// no header, the script's path), in this order: the run has not ended
/// (`run_ended`); `pass` is the run's latest pass and live
/// (`stale_pass`); `raw` is a path of this run, and, for an agent call,
/// the path's epoch is the current one and call `n` of it is an agent
/// call, `Started`, whose `tries` is `k` (`wrong_agent`). The script's own path passes only with
/// `script` (the gateway; a script makes no model call).
///
/// # Errors
///
/// The outer error: SQLite failures. The inner one: [`RunRefused`].
pub fn check(
    db: &Connection,
    run: RunId,
    pass: u32,
    raw: Option<&str>,
    script: bool,
) -> Result<std::result::Result<RunCaller, RunRefused>> {
    let (procedure, epoch) = match live(db, run, pass, true)? {
        Ok(live) => live,
        Err(refused) => return Ok(Err(refused)),
    };
    let path = match path_of(run, raw) {
        Ok(p) => p,
        Err(refused) => return Ok(Err(refused)),
    };
    let ok = match path {
        RunPath::Script(_) => script,
        RunPath::Call { epoch: e, n, k, .. } => {
            e == epoch && agent_call(db, run, epoch, n, k, &["started"])?
        }
    };
    if !ok {
        let what = if script {
            "the script's own path or the path of a started agent call"
        } else {
            "the path of a started agent call: the script makes no model call"
        };
        return Ok(Err(RunRefused::wrong(format!(
            "x-daffy-agent is {path}, which is not {what} of run {run} (epoch {epoch}). Report this as a bug"
        ))));
    }
    Ok(Ok(RunCaller { path, procedure, epoch }))
}

/// The check of a replica request (`/v1/replica…`) of caller
/// `Run(run, pass)` for the log `raw` names (`fleetd/procedures.md`,
/// "Data"): `pass` is the run's latest pass and live (`stale_pass`), and
/// `raw` is an agent call's path of this run and its current epoch, with
/// call `n` an agent call, `Started` or `Done`, whose `tries` is `k`
/// (`wrong_agent`). An ended run is no refusal: a call's log may push its
/// tail after its result. The script's own path has no log.
///
/// # Errors
///
/// The outer error: SQLite failures. The inner one: [`RunRefused`].
pub fn check_log(
    db: &Connection,
    run: RunId,
    pass: u32,
    raw: Option<&str>,
) -> Result<std::result::Result<RunCaller, RunRefused>> {
    let (procedure, epoch) = match live(db, run, pass, false)? {
        Ok(live) => live,
        Err(refused) => return Ok(Err(refused)),
    };
    let path = match path_of(run, raw) {
        Ok(p) => p,
        Err(refused) => return Ok(Err(refused)),
    };
    let ok = match path {
        RunPath::Script(_) => false,
        RunPath::Call { epoch: e, n, k, .. } => {
            e == epoch && agent_call(db, run, epoch, n, k, &["started", "done"])?
        }
    };
    if !ok {
        return Ok(Err(RunRefused::wrong(format!(
            "x-daffy-agent is {path}, which is not the log of an agent call of run {run} (epoch {epoch}): only an agent call's log is replicated. Report this as a bug"
        ))));
    }
    Ok(Ok(RunCaller { path, procedure, epoch }))
}

/// Run `run`'s procedure and current epoch when `pass` is its live
/// latest pass (else `stale_pass`) and, with `ended`, the run has not
/// ended (else `run_ended`, checked first).
fn live(
    db: &Connection,
    run: RunId,
    pass: u32,
    ended: bool,
) -> Result<std::result::Result<(String, u32), RunRefused>> {
    let id = i64::try_from(run.0).unwrap_or(i64::MAX);
    let row: Option<(String, String, u32)> = db
        .query_row("SELECT procedure, status, epoch FROM runs WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((procedure, status, epoch)) = row else {
        return Ok(Err(RunRefused::Stale(format!(
            "pass {pass} of run {run}: there is no run {run}. This VM's runner stops; the sweep removes the VM"
        ))));
    };
    if ended && ENDED.contains(&status.as_str()) {
        let text = format!(
            "run {run} of {procedure} has ended ({status}): none of its model or tool calls runs"
        );
        return Ok(Err(RunRefused::Refused(Refusal::new(Code::RunEnded, text))));
    }
    let latest: Option<(u32, Option<i64>)> = db
        .query_row(
            "SELECT pass, ended_at FROM run_passes WHERE run = ?1 ORDER BY pass DESC LIMIT 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if latest != Some((pass, None)) {
        let now = latest.map_or_else(|| "none".to_owned(), |(p, _)| p.to_string());
        return Ok(Err(RunRefused::Stale(format!(
            "pass {pass} of run {run} is not its live current pass (latest: {now}). This VM's runner stops; the sweep removes the VM"
        ))));
    }
    Ok(Ok((procedure, epoch)))
}

/// The path `raw` names, a path of `run` (`None`: the script's own).
fn path_of(run: RunId, raw: Option<&str>) -> std::result::Result<RunPath, RunRefused> {
    let script_path = RunPath::Script(run).to_string();
    let raw = raw.unwrap_or(&script_path);
    match RunPath::parse(raw) {
        Some(p) if p.run() == run => Ok(p),
        _ => Err(RunRefused::wrong(format!(
            "x-daffy-agent is {raw}, but this VM runs run {run}: its paths are {script_path}, {script_path}/c<n>-<k> and {script_path}/e<epoch>-c<n>-<k>. Report this as a bug"
        ))),
    }
}

/// Whether call `n` of `run`'s `epoch` is an agent call on try `k` in one
/// of `states`.
fn agent_call(
    db: &Connection,
    run: RunId,
    epoch: u32,
    n: u32,
    k: u32,
    states: &[&str],
) -> Result<bool> {
    let id = i64::try_from(run.0).unwrap_or(i64::MAX);
    let state: Option<String> = db
        .query_row(
            "SELECT state FROM run_calls WHERE run = ?1 AND epoch = ?2 AND n = ?3 AND kind = ?4
               AND tries = ?5",
            params![id, epoch, n, CallKind::Agent.as_str(), k],
            |r| r.get(0),
        )
        .optional()?;
    Ok(state.is_some_and(|s| states.contains(&s.as_str())))
}

/// The script's `execute` of call `n` (check 2 of the gateway for
/// `run-<id>`): call `n` of `run`'s `epoch` is an `execute`, `Started`,
/// of `tool` with `args`. `None` when it is; else the `not_logged` text.
///
/// # Errors
///
/// SQLite failures; a row this binary cannot read.
pub fn execute_logged(
    db: &Connection,
    run: RunId,
    epoch: u32,
    n: u32,
    tool: &str,
    args: &serde_json::Value,
) -> Result<Option<String>> {
    let entry = runs::entry(db, run, epoch, n).map_err(|e| match e {
        runs::RunError::Fleet(e) => e,
        other => FleetError::Storage { detail: other.to_string() },
    })?;
    let hash = super::journal::call_hash(CallKind::Execute, tool, args);
    let Some(entry) = entry else {
        return Ok(Some(format!(
            "run {run} has no call {n} in epoch {epoch}. Only a call that the runner reported goes to a backend; if agentd sent it, report this as a bug"
        )));
    };
    if entry.kind != CallKind::Execute || entry.name != tool || entry.args_hash != hash {
        return Ok(Some(format!(
            "call {n} of run {run} is logged as {} {} with hash {}, not execute {tool} with {hash}. Only the call the runner reported goes to a backend; if agentd sent it, report this as a bug",
            entry.kind.as_str(),
            entry.name,
            entry.args_hash,
        )));
    }
    if entry.done.is_some() {
        return Ok(Some(format!(
            "call {n} of run {run} is done in the journal: the runner answers it from there. If agentd sent it, report this as a bug"
        )));
    }
    Ok(None)
}

#[cfg(test)]
#[path = "attribution_tests.rs"]
mod tests;
