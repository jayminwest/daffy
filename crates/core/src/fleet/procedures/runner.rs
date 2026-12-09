//! fleetd's side of a run's passes (`fleetd/procedures.md`, "Runner API",
//! "Run lifecycle", "Lost passes"): each answer of the runner API on the
//! journal (`procedure::runs`), the run's end, a lost pass, the timeout and
//! cancel. Every function is one transaction; each one that ends a pass
//! returns its VM as [`Freed`], which fleetd then removes.
//!
//! Only a run's current pass gets answers ([`current`]): a pass that is
//! not the run's newest live one gets `stale_pass`, and every pass of an
//! ended run `run_ended` (invariant 4).

use std::fmt::Write as _;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::store::transaction;
use super::{ProcedureError, Version, get};
use crate::Timestamp;
use crate::fleet::{Actor, AgentName, FleetDb, FleetKind, FleetTx, definitions};
use crate::procedure::attribution::RunPath;
use crate::procedure::journal::{Call, CallKind, Decision, Done, Outcome, RunId, TooMany};
use crate::procedure::passes::{self, End};
use crate::procedure::runs::{self, RunError};
use crate::procedure::wire::{CallDone, Decided, Ended, Report, RunEnd, RunInfo, RunLimits};
use crate::procedure::{OnLost, Opts, call_definition};

type Result<T> = std::result::Result<T, ProcedureError>;

/// The statuses a run never leaves.
pub const ENDED: [&str; 3] = ["succeeded", "failed", "cancelled"];

/// A pass that ended here, whose VM fleetd removes next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Freed {
    pub run: RunId,
    pub pass: u32,
    pub vm: String,
}

/// Kind `run_ended`: a run reached a terminal status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunEnded {
    pub run: RunId,
    pub procedure: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

impl FleetKind for RunEnded {
    const KIND: &'static str = "run_ended";
    const V: u32 = 1;
}

/// A terminal status and what it records.
#[derive(Debug, Clone, PartialEq)]
pub enum Terminal {
    Succeeded(Value),
    Failed { code: String, message: String },
    Cancelled { code: String, message: String },
}

/// The answer to a call report.
#[derive(Debug, Clone, PartialEq)]
pub enum Reported {
    /// The decision, committed.
    Decided(Decided),
    /// The decision failed the run (`diverged`, `too_many`): the runner
    /// gets 409 with `code` and `message`.
    Failed { code: &'static str, message: String, freed: Vec<Freed> },
}

fn i(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// A run as the runner API reads it.
pub(super) struct Current {
    epoch: u32,
    procedure: String,
    version: u64,
}

/// `run` if `pass` is its current pass: its newest, still live, and the
/// run not ended.
///
/// # Errors
///
/// [`ProcedureError::RunEnded`]; [`ProcedureError::StalePass`] for any
/// other pass, or a run fleet.db does not have (a zombie of a lost DB).
pub(super) fn current(db: &Connection, run: RunId, pass: u32) -> Result<Current> {
    let row: Option<(String, u32, String, i64, Option<u32>)> = db
        .query_row(
            "SELECT status, epoch, procedure, version,
                    (SELECT MAX(pass) FROM run_passes WHERE run = runs.id AND ended_at IS NULL)
               FROM runs WHERE id = ?1",
            [i(run.0)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let stale = ProcedureError::StalePass { run: run.0, pass };
    let Some((status, epoch, procedure, version, live)) = row else { return Err(stale) };
    if ENDED.contains(&status.as_str()) {
        return Err(ProcedureError::RunEnded { run: run.0, status });
    }
    if live != Some(pass) {
        return Err(stale);
    }
    Ok(Current { epoch, procedure, version: u64::try_from(version).unwrap_or(0) })
}

fn version(db: &Connection, c: &Current) -> Result<Version> {
    get(db, &c.procedure, c.version)
}

/// `GET /v1/proc/run`: the pass's runner asks. The pass is seen and the run
/// `running`.
///
/// # Errors
///
/// [`current`]'s; SQLite failures.
pub fn take(db: &mut FleetDb, run: RunId, pass: u32, heartbeat_ms: u64) -> Result<RunInfo> {
    transaction(db, |tx| {
        let c = current(tx.db(), run, pass)?;
        passes::seen(tx, run, pass, "")?;
        tx.db().execute(
            "UPDATE runs SET status = 'running', started_at = COALESCE(started_at, ?2)
              WHERE id = ?1 AND status IN ('queued', 'starting')",
            params![i(run.0), tx.now().as_millis()],
        )?;
        let (input, seed, started): (String, Vec<u8>, i64) = tx.db().query_row(
            "SELECT input, seed, started_at FROM runs WHERE id = ?1",
            [i(run.0)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let v = version(tx.db(), &c)?;
        let limits = &v.meta.limits;
        Ok(RunInfo {
            run: run.0,
            pass,
            epoch: c.epoch,
            procedure: c.procedure,
            version: c.version,
            script: v.text,
            input: serde_json::from_str(&input).map_err(crate::fleet::FleetError::from)?,
            seed: seed.iter().fold(String::new(), |mut s, b| {
                let _ = write!(s, "{b:02x}");
                s
            }),
            started_at: Timestamp(started),
            limits: RunLimits {
                parallel: limits.parallel,
                timeout_ms: u64::try_from(limits.timeout.as_millis()).unwrap_or(u64::MAX),
            },
            heartbeat_ms,
        })
    })
}

/// `POST /v1/proc/heartbeat`.
///
/// # Errors
///
/// [`current`]'s; SQLite failures.
pub fn beat(db: &mut FleetDb, run: RunId, pass: u32, runtime: &str) -> Result<()> {
    transaction(db, |tx| {
        current(tx.db(), run, pass)?;
        passes::beat(tx, run, pass, runtime)?;
        Ok(())
    })
}

/// `POST /v1/proc/calls/<n>`: the replay decision on the journal, committed.
/// For an agent call that runs, its definition: `call_definition` over its
/// base agent's latest text. A definition that is not valid makes the call
/// `Done` with `bad_args`, answered at once.
///
/// # Errors
///
/// [`current`]'s; a new call that is not the journal's next (`conflict`);
/// SQLite failures.
pub fn report(db: &mut FleetDb, run: RunId, pass: u32, n: u32, asked: &Report) -> Result<Reported> {
    transaction(db, |tx| {
        let cur = current(tx.db(), run, pass)?;
        let max_calls = version(tx.db(), &cur)?.meta.limits.max_calls;
        let call = Call::new(n, asked.kind, asked.name.clone(), asked.args.clone());
        let decision = runs::report(tx, run, cur.epoch, pass, &call, max_calls)?;
        let word = decision.code();
        let plain = |word: &str| Decided {
            decision: word.to_owned(),
            done: None,
            tries: None,
            definition: None,
            prompt: None,
        };
        let (code, message) = match decision {
            Decision::Answer(done) => {
                return Ok(Reported::Decided(Decided { done: Some(done), ..plain("answer") }));
            }
            Decision::Run | Decision::RunAgain { .. } if asked.kind == CallKind::Agent => {
                return agent(tx, run, cur.epoch, n, &asked.args, plain(word))
                    .map(Reported::Decided);
            }
            Decision::Run | Decision::RunAgain { .. } | Decision::Resend => {
                return Ok(Reported::Decided(plain(word)));
            }
            Decision::TooMany(t) => (TooMany::CODE, t.to_string()),
            Decision::Diverged(d) => (crate::procedure::journal::Diverged::CODE, d.message(run)),
        };
        let end = Terminal::Failed { code: code.to_owned(), message: message.clone() };
        let freed = finish(tx, run, &end, End::Done, &Actor::Fleetd)?;
        Ok(Reported::Failed { code: word, message, freed })
    })
}

/// An agent call that runs: its try, definition and prompt; or `Done`
/// `bad_args` when its definition cannot be built, `model_not_allowed`
/// when the caps refuse its model. A failed read of the caps is an error.
fn agent(
    tx: &mut FleetTx<'_>,
    run: RunId,
    epoch: u32,
    n: u32,
    args: &Value,
    plain: Decided,
) -> Result<Decided> {
    let tries: u32 = tx.db().query_row(
        "SELECT tries FROM run_calls WHERE run = ?1 AND epoch = ?2 AND n = ?3",
        params![i(run.0), epoch, n],
        |r| r.get(0),
    )?;
    let built = Opts::from_json(args).map_err(|m| ("bad_args", m)).and_then(|opts| {
        let base = match &opts.definition {
            None => None,
            Some(name) => Some(base(tx.db(), name).map_err(|m| ("bad_args", m))?),
        };
        let path = RunPath::Call { run, epoch, n, k: tries }.to_string();
        call_definition(base.as_deref(), &opts, &path)
            .map(|(text, _)| (text, opts.prompt.clone()))
            .map_err(|e| ("bad_args", crate::definition::render(&e).trim().to_owned()))
    });
    let built = match built {
        Ok((text, prompt)) => match super::caps::call_refusal(tx.db(), run, &text)? {
            Some(refusal) => Err(("model_not_allowed", refusal)),
            None => Ok((text, prompt)),
        },
        Err(e) => Err(e),
    };
    match built {
        Ok((definition, prompt)) => Ok(Decided {
            tries: Some(tries),
            definition: Some(definition),
            prompt: Some(prompt),
            ..plain
        }),
        Err((code, message)) => {
            let outcome = Outcome::Error { code: code.into(), message };
            let ended_at = runs::complete(tx, run, epoch, n, &outcome, None)?;
            let done = Done { outcome, result: None, ended_at };
            Ok(Decided { decision: "answer".into(), done: Some(done), ..plain })
        }
    }
}

/// The latest text of agent `name`, an agent call's `definition`.
fn base(db: &Connection, name: &str) -> std::result::Result<String, String> {
    let no = |e: &dyn std::fmt::Display| format!("agent(opts): definition: {e}");
    let agent = AgentName::parse(name).map_err(|e| no(&e))?;
    definitions::latest(db, agent).map(|v| v.text).map_err(|e| no(&e))
}

/// `POST /v1/proc/calls/<n>/done`: the entry is `Done`; its `ended_at` is
/// the script's clock. An ok result over `max_result` bytes is stored as
/// the error `bad_value`. A repeat of a done call answers its `ended_at`.
///
/// # Errors
///
/// [`current`]'s; a call that was never started (`conflict`); SQLite
/// failures.
pub fn call_done(
    db: &mut FleetDb,
    run: RunId,
    pass: u32,
    n: u32,
    asked: &CallDone,
    max_result: usize,
) -> Result<Ended> {
    transaction(db, |tx| {
        let epoch = current(tx.db(), run, pass)?.epoch;
        let (outcome, result) = match (&asked.outcome, &asked.result) {
            (Outcome::Ok, Some(v)) if too_big(v, max_result).is_some() => {
                let size = too_big(v, max_result).unwrap_or_default();
                let message = format!(
                    "the value is {size} bytes as JSON, over daffy.fleet.proc.maxResult ({max_result} bytes)"
                );
                (Outcome::Error { code: "bad_value".into(), message }, None)
            }
            (o, r) => (o.clone(), r.clone()),
        };
        match runs::complete(tx, run, epoch, n, &outcome, result.as_ref()) {
            Ok(ended_at) => Ok(Ended { ended_at }),
            Err(RunError::NotStarted { .. }) => {
                let journal = runs::journal(tx.db(), run, epoch)?;
                let done = journal.into_iter().find(|e| e.n == n).and_then(|e| e.done);
                done.map(|d| Ended { ended_at: d.ended_at })
                    .ok_or(ProcedureError::Run(RunError::NotStarted { run, n }))
            }
            Err(e) => Err(e.into()),
        }
    })
}

/// The size of `v` as JSON when it is over `max` bytes.
fn too_big(v: &Value, max: usize) -> Option<usize> {
    let size = serde_json::to_string(v).map_or(usize::MAX, |s| s.len());
    (size > max).then_some(size)
}

/// `POST /v1/proc/end`: the run ends with the script's result or error, or
/// the pass is lost ([`lose`]). A result over `max_result` bytes fails
/// the run `bad_result`.
///
/// # Errors
///
/// [`current`]'s; SQLite failures.
pub fn end(
    db: &mut FleetDb,
    run: RunId,
    pass: u32,
    e: &RunEnd,
    max_result: usize,
) -> Result<Vec<Freed>> {
    transaction(db, |tx| {
        current(tx.db(), run, pass)?;
        let end = match e {
            RunEnd::Lost { lost } => return lost_pass(tx, run, pass, End::Lost, lost),
            RunEnd::Ok { result, .. } => match too_big(result, max_result) {
                None => Terminal::Succeeded(result.clone()),
                Some(size) => Terminal::Failed {
                    code: "bad_result".into(),
                    message: format!(
                        "the script returned {size} bytes of JSON, over daffy.fleet.proc.maxResult ({max_result} bytes)"
                    ),
                },
            },
            RunEnd::Error { error } => {
                Terminal::Failed { code: error.code.clone(), message: error.message.clone() }
            }
        };
        finish(tx, run, &end, End::Done, &Actor::Fleetd)
    })
}

/// Ends `run` with `end` unless it has ended, and each of its live passes
/// with `how`; appends `run_ended`. The passes' VMs are fleetd's to remove.
///
/// # Errors
///
/// SQLite failures.
pub fn finish(
    tx: &mut FleetTx<'_>,
    run: RunId,
    end: &Terminal,
    how: End,
    by: &Actor,
) -> Result<Vec<Freed>> {
    let (status, code, message, result) = match end {
        Terminal::Succeeded(v) => ("succeeded", None, None, Some(serde_json::to_string(v))),
        Terminal::Failed { code, message } => ("failed", Some(code), Some(message), None),
        Terminal::Cancelled { code, message } => ("cancelled", Some(code), Some(message), None),
    };
    let changed = tx.db().execute(
        "UPDATE runs SET status = ?2, error_code = ?3, error = ?4, result = ?5, ended_at = ?6
          WHERE id = ?1 AND status NOT IN ('succeeded', 'failed', 'cancelled')",
        params![
            i(run.0),
            status,
            code,
            message,
            result.transpose().map_err(crate::fleet::FleetError::from)?,
            tx.now().as_millis()
        ],
    )?;
    if changed == 0 {
        return Ok(Vec::new());
    }
    let live: Vec<u32> = {
        let mut stmt = tx
            .db()
            .prepare_cached("SELECT pass FROM run_passes WHERE run = ?1 AND ended_at IS NULL")?;
        stmt.query_map([i(run.0)], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
    };
    let mut freed = Vec::new();
    for pass in live {
        if let Some(vm) = passes::end(tx, run, pass, how)? {
            freed.push(Freed { run, pass, vm });
        }
    }
    let procedure: String =
        tx.db().query_row("SELECT procedure FROM runs WHERE id = ?1", [i(run.0)], |r| r.get(0))?;
    let row = RunEnded { run, procedure, status: status.into(), error_code: code.cloned() };
    tx.append(by, None, &row)?;
    Ok(freed)
}

/// A pass that is lost (`how` `lost`) or whose VM failed (`vm_failed`),
/// with why: it ends, then [`settle`] runs.
///
/// # Errors
///
/// SQLite failures.
pub fn lose(db: &mut FleetDb, run: RunId, pass: u32, how: End, why: &str) -> Result<Vec<Freed>> {
    transaction(db, |tx| lost_pass(tx, run, pass, how, why))
}

fn lost_pass(
    tx: &mut FleetTx<'_>,
    run: RunId,
    pass: u32,
    how: End,
    why: &str,
) -> Result<Vec<Freed>> {
    let mut freed = Vec::new();
    if let Some(vm) = passes::end(tx, run, pass, how)? {
        freed.push(Freed { run, pass, vm });
    }
    freed.extend(settled(tx, run, why)?);
    Ok(freed)
}

/// What a run whose pass ended without its end does next (K5, the minimal
/// policy; daffy-40e261 owns the rest): nothing while it has a live pass or
/// has ended. At `limits.max_passes` passes since it was queued it fails
/// (`vm_failed` when none of them ran a call, else `lost`). Else with no
/// call in its epoch it is queued again whatever `on_lost` says; else
/// `resume` queues it again (the same epoch: the next runner replays),
/// `restart` queues it in a new epoch, `fail` fails it `lost`.
///
/// # Errors
///
/// SQLite failures.
pub fn settle(db: &mut FleetDb, run: RunId, why: &str) -> Result<Vec<Freed>> {
    transaction(db, |tx| settled(tx, run, why))
}

fn settled(tx: &mut FleetTx<'_>, run: RunId, why: &str) -> Result<Vec<Freed>> {
    let id = i(run.0);
    let row: Option<(String, u32, String, i64, i64, bool)> = tx
        .db()
        .query_row(
            "SELECT status, epoch, procedure, version, queued_at,
                    EXISTS (SELECT 1 FROM run_passes WHERE run = runs.id AND ended_at IS NULL)
               FROM runs WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let Some((status, epoch, procedure, version, queued_at, live)) = row else {
        return Ok(Vec::new());
    };
    if live || ENDED.contains(&status.as_str()) {
        return Ok(Vec::new());
    }
    let meta = get(tx.db(), &procedure, u64::try_from(version).unwrap_or(0))?.meta;
    let (passes, ran): (u32, u32) = tx.db().query_row(
        "SELECT COUNT(*),
                (SELECT COUNT(*) FROM run_calls c WHERE c.run = ?1 AND c.pass IN
                   (SELECT pass FROM run_passes WHERE run = ?1 AND created_at >= ?2))
           FROM run_passes WHERE run = ?1 AND created_at >= ?2",
        params![id, queued_at],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let fail = |code: &str, message: String| Terminal::Failed { code: code.into(), message };
    if passes >= meta.limits.max_passes {
        let code = if ran == 0 { "vm_failed" } else { "lost" };
        let message =
            format!("run {} ended no pass of {passes} (limits.max_passes); the last: {why}", run.0);
        return finish(tx, run, &fail(code, message), End::Done, &Actor::Fleetd);
    }
    let calls: u32 = tx.db().query_row(
        "SELECT COUNT(*) FROM run_calls WHERE run = ?1 AND epoch = ?2",
        params![id, epoch],
        |r| r.get(0),
    )?;
    let next_epoch = match meta.on_lost {
        _ if calls == 0 => epoch,
        OnLost::Resume => epoch,
        OnLost::Restart => epoch + 1,
        OnLost::Fail => {
            let message = format!("a pass of run {} was lost: {why}", run.0);
            return finish(tx, run, &fail("lost", message), End::Done, &Actor::Fleetd);
        }
    };
    tx.db().execute(
        "UPDATE runs SET status = 'queued', epoch = ?2 WHERE id = ?1",
        params![id, next_epoch],
    )?;
    Ok(Vec::new())
}

/// Fails each `starting` or `running` run past its `limits.timeout` since
/// `started_at`: `timeout`.
///
/// # Errors
///
/// SQLite failures.
pub fn time_out(db: &mut FleetDb) -> Result<Vec<Freed>> {
    transaction(db, |tx| {
        let now = tx.now().as_millis();
        let rows: Vec<(i64, String, i64, i64)> = {
            let mut stmt = tx.db().prepare_cached(
                "SELECT id, procedure, version, started_at FROM runs
                  WHERE status IN ('starting', 'running') AND started_at IS NOT NULL",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut freed = Vec::new();
        for (id, procedure, version, started) in rows {
            let timeout =
                get(tx.db(), &procedure, u64::try_from(version).unwrap_or(0))?.meta.limits.timeout;
            let ms = i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX);
            if started.saturating_add(ms) > now {
                continue;
            }
            let run = RunId(u64::try_from(id).unwrap_or(0));
            let message =
                format!("run {} ran past its limits.timeout ({}s)", run.0, timeout.as_secs());
            let end = Terminal::Failed { code: "timeout".into(), message };
            freed.extend(finish(tx, run, &end, End::Done, &Actor::Fleetd)?);
        }
        Ok(freed)
    })
}

/// `daffy proc cancel`: the run is `cancelled` `operator` with `reason`
/// (or who cancelled it), and its live pass ends `cancelled`.
///
/// # Errors
///
/// [`ProcedureError::NoRun`]; [`ProcedureError::Ended`] for a run that has
/// ended; SQLite failures.
pub fn cancel(db: &mut FleetDb, run: RunId, by: &Actor, reason: &str) -> Result<Vec<Freed>> {
    transaction(db, |tx| {
        let status: Option<String> = tx
            .db()
            .query_row("SELECT status FROM runs WHERE id = ?1", [i(run.0)], |r| r.get(0))
            .optional()?;
        let Some(status) = status else { return Err(ProcedureError::NoRun { run: run.0 }) };
        if ENDED.contains(&status.as_str()) {
            return Err(ProcedureError::Ended { run: run.0, status });
        }
        let message =
            if reason.is_empty() { format!("cancelled by {by}") } else { reason.to_owned() };
        let end = Terminal::Cancelled { code: "operator".into(), message };
        finish(tx, run, &end, End::Cancelled, by)
    })
}
