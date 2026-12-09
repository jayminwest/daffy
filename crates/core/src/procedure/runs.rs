//! The run journal in `fleet.db` (`fleetd/procedures.md`, "Tables"): the
//! `runs` and `run_calls` tables, and the one write per call report and
//! per call end. fleetd is the only writer (K3).
//!
//! [`report`] is the replay decision applied: it reads entry `n`, runs
//! [`decide`], and commits what the decision needs (an entry `Started`, a
//! new try, the resending pass) in the caller's transaction, before the
//! runner acts on it (procedure invariant 2). [`complete`] makes an entry
//! `Done` once; a `Done` row never changes (invariant 3). The run's
//! lifecycle (statuses, passes, logs) is fleetd's procedures feature.

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::Value;

use super::journal::{Call, Decision, Done, Entry, ForkError, Outcome, RunId, decide, fork};
use crate::Timestamp;
use crate::fleet::{FleetError, FleetTx, Schema};

/// The run journal's tables. Never rename `procedure_runs`.
pub const SCHEMA: Schema = Schema {
    feature: "procedure_runs",
    migrations: &[
        // 1: runs and their journals.
        "CREATE TABLE runs (
           id          INTEGER PRIMARY KEY,
           procedure   TEXT    NOT NULL REFERENCES procedures(name),
           version     INTEGER NOT NULL,
           trigger     TEXT    NOT NULL,
           actor       TEXT    NOT NULL,
           input       TEXT    NOT NULL,
           seed        BLOB    NOT NULL,
           depth       INTEGER NOT NULL DEFAULT 0,
           parent_run  INTEGER REFERENCES runs(id),
           fork_at     INTEGER,
           epoch       INTEGER NOT NULL DEFAULT 1,
           status      TEXT    NOT NULL,
           error_code  TEXT,
           error       TEXT,
           result      TEXT,
           cost_micros INTEGER NOT NULL DEFAULT 0,
           queued_at   INTEGER NOT NULL,
           started_at  INTEGER,
           ended_at    INTEGER
         );
         CREATE INDEX runs_procedure ON runs(procedure, id);
         CREATE INDEX runs_status ON runs(status, queued_at);
         CREATE TABLE run_calls (
           run         INTEGER NOT NULL REFERENCES runs(id),
           epoch       INTEGER NOT NULL,
           n           INTEGER NOT NULL,
           kind        TEXT    NOT NULL,
           name        TEXT    NOT NULL,
           args        TEXT    NOT NULL,
           args_hash   TEXT    NOT NULL,
           state       TEXT    NOT NULL,
           outcome     TEXT,
           error_code  TEXT,
           error       TEXT,
           result      TEXT,
           pass        INTEGER NOT NULL,
           tries       INTEGER NOT NULL DEFAULT 1,
           started_at  INTEGER NOT NULL,
           ended_at    INTEGER,
           copied_from INTEGER,
           PRIMARY KEY (run, epoch, n)
         );",
    ],
};

/// A failure of the run journal. Each has a stable [`code`](RunError::code).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RunError {
    #[error("no run {run}")]
    NoRun { run: RunId },
    /// A call reported out of order: the journal's next `n` is `next`
    /// (procedure invariant 4).
    #[error("run {run}: call {n} reported before call {next}")]
    OutOfOrder { run: RunId, n: u32, next: u32 },
    /// An end for a call that is not `Started`: unknown, or `Done`.
    #[error("run {run}: call {n} is not started")]
    NotStarted { run: RunId, n: u32 },
    #[error(transparent)]
    Fork(#[from] ForkError),
    #[error(transparent)]
    Fleet(#[from] FleetError),
}

impl RunError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoRun { .. } => "not_found",
            Self::OutOfOrder { .. } | Self::NotStarted { .. } => "conflict",
            Self::Fork(e) => e.code(),
            Self::Fleet(e) => e.code(),
        }
    }

    /// What the operator can do about it: a storage failure's.
    #[must_use]
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            Self::Fleet(e) => e.hint(),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for RunError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Fleet(e.into())
    }
}

impl From<serde_json::Error> for RunError {
    fn from(e: serde_json::Error) -> Self {
        Self::Fleet(e.into())
    }
}

type Result<T> = std::result::Result<T, RunError>;

/// A run as a trigger queues it. Its `version`, `input` and `seed` never
/// change.
#[derive(Debug, Clone, PartialEq)]
pub struct NewRun {
    pub procedure: String,
    pub version: u64,
    /// `manual`, `schedule`, `agent`, `url`, `fleet`, `slack` or `fork`.
    pub trigger: String,
    pub actor: String,
    pub input: Value,
    pub seed: [u8; 32],
    pub depth: u32,
    /// A fork: the parent run and the first call that runs fresh.
    pub fork_of: Option<(RunId, u32)>,
}

fn i(v: impl TryInto<i64>) -> i64 {
    v.try_into().unwrap_or(i64::MAX)
}

fn run_id(id: i64) -> RunId {
    RunId(u64::try_from(id).unwrap_or(0))
}

/// Inserts `run` as `queued`, at the transaction's time.
///
/// # Errors
///
/// SQLite failures, among them a procedure that is not in `procedures`.
pub fn insert(tx: &FleetTx<'_>, run: &NewRun) -> Result<RunId> {
    let (parent, at) = run.fork_of.map_or((None, None), |(p, at)| (Some(i(p.0)), Some(at)));
    tx.db().execute(
        "INSERT INTO runs (procedure, version, trigger, actor, input, seed, depth, parent_run,
                           fork_at, status, queued_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'queued', ?10)",
        params![
            run.procedure,
            i(run.version),
            run.trigger,
            run.actor,
            serde_json::to_string(&run.input)?,
            run.seed.as_slice(),
            run.depth,
            parent,
            at,
            tx.now().as_millis(),
        ],
    )?;
    Ok(run_id(tx.db().last_insert_rowid()))
}

/// The run's current epoch.
///
/// # Errors
///
/// [`RunError::NoRun`]; SQLite failures.
pub fn epoch(db: &Connection, run: RunId) -> Result<u32> {
    db.query_row("SELECT epoch FROM runs WHERE id = ?1", [i(run.0)], |r| r.get(0))
        .optional()?
        .ok_or(RunError::NoRun { run })
}

const SELECT: &str = "SELECT n, kind, name, args, args_hash, outcome, error_code, error, result,
        pass, tries, started_at, ended_at, copied_from FROM run_calls";

fn corrupt(i: usize, e: &dyn std::fmt::Display) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, e.to_string().into())
}

fn json(i: usize, text: Option<String>) -> rusqlite::Result<Option<Value>> {
    text.map(|t| serde_json::from_str(&t).map_err(|e| corrupt(i, &e))).transpose()
}

fn decode(r: &Row<'_>) -> rusqlite::Result<Entry> {
    let kind: String = r.get(1)?;
    let hash: String = r.get(4)?;
    let ended: Option<i64> = r.get(12)?;
    let outcome: Option<String> = r.get(5)?;
    let done = match (outcome.as_deref(), ended) {
        (None, _) => None,
        (Some(word), Some(ended)) => {
            let outcome = if word == "ok" {
                Outcome::Ok
            } else {
                Outcome::Error {
                    code: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                    message: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
                }
            };
            let result = json(8, r.get(8)?)?;
            Some(Done { outcome, result, ended_at: Timestamp(ended) })
        }
        (Some(_), None) => return Err(corrupt(12, &"a done call with no ended_at")),
    };
    let copied: Option<i64> = r.get(13)?;
    Ok(Entry {
        n: r.get(0)?,
        kind: kind.parse().map_err(|e| corrupt(1, &e))?,
        name: r.get(2)?,
        args: json(3, Some(r.get(3)?))?.unwrap_or_default(),
        args_hash: hash.parse().map_err(|e| corrupt(4, &e))?,
        done,
        pass: r.get(9)?,
        tries: r.get(10)?,
        started_at: Timestamp(r.get(11)?),
        copied_from: copied.map(run_id),
    })
}

/// The journal of `run`'s `epoch`, by `n`.
///
/// # Errors
///
/// SQLite failures; a row this binary cannot read is `corrupt`.
pub fn journal(db: &Connection, run: RunId, epoch: u32) -> Result<Vec<Entry>> {
    let mut stmt =
        db.prepare_cached(&format!("{SELECT} WHERE run = ?1 AND epoch = ?2 ORDER BY n"))?;
    let rows = stmt.query_map(params![i(run.0), epoch], decode)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Entry `n` of `run`'s `epoch`, if there is one.
pub(crate) fn entry(db: &Connection, run: RunId, epoch: u32, n: u32) -> Result<Option<Entry>> {
    let mut stmt =
        db.prepare_cached(&format!("{SELECT} WHERE run = ?1 AND epoch = ?2 AND n = ?3"))?;
    Ok(stmt.query_row(params![i(run.0), epoch, n], decode).optional()?)
}

fn put(db: &Connection, run: RunId, epoch: u32, e: &Entry) -> Result<()> {
    let (outcome, code, message) = match e.done.as_ref().map(|d| &d.outcome) {
        None => (None, None, None),
        Some(Outcome::Ok) => (Some("ok"), None, None),
        Some(Outcome::Error { code, message }) => {
            (Some("error"), Some(code.as_str()), Some(message.as_str()))
        }
    };
    let result = e.done.as_ref().and_then(|d| d.result.as_ref()).map(serde_json::to_string);
    db.execute(
        "INSERT INTO run_calls (run, epoch, n, kind, name, args, args_hash, state, outcome,
                                error_code, error, result, pass, tries, started_at, ended_at,
                                copied_from)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        params![
            i(run.0),
            epoch,
            e.n,
            e.kind.as_str(),
            e.name,
            serde_json::to_string(&e.args)?,
            e.args_hash.as_str(),
            e.state(),
            outcome,
            code,
            message,
            result.transpose()?,
            e.pass,
            e.tries,
            e.started_at.as_millis(),
            e.done.as_ref().map(|d| d.ended_at.as_millis()),
            e.copied_from.map(|r| i(r.0)),
        ],
    )?;
    Ok(())
}

/// Call `call` of `run`'s `epoch`, reported by `pass`: the replay
/// decision, with what it needs committed in `tx`. `Run` appends the
/// entry `Started`; `RunAgain` records the new try and pass; `Resend`
/// the pass. The other decisions write nothing: failing the run is the
/// caller's.
///
/// # Errors
///
/// [`RunError::OutOfOrder`] for a new call that is not the journal's next;
/// SQLite failures.
pub fn report(
    tx: &FleetTx<'_>,
    run: RunId,
    epoch: u32,
    pass: u32,
    call: &Call,
    max_calls: u32,
) -> Result<Decision> {
    let db = tx.db();
    let logged = entry(db, run, epoch, call.n)?;
    let decision = decide(logged.as_ref(), call, max_calls);
    match &decision {
        Decision::Run => {
            let next: u32 = db.query_row(
                "SELECT COUNT(*) + 1 FROM run_calls WHERE run = ?1 AND epoch = ?2",
                params![i(run.0), epoch],
                |r| r.get(0),
            )?;
            if call.n != next {
                return Err(RunError::OutOfOrder { run, n: call.n, next });
            }
            put(db, run, epoch, &Entry::started(call, pass, tx.now()))?;
        }
        Decision::RunAgain { tries } => {
            db.execute(
                "UPDATE run_calls SET pass = ?4, tries = ?5, started_at = ?6
                  WHERE run = ?1 AND epoch = ?2 AND n = ?3 AND state = 'started'",
                params![i(run.0), epoch, call.n, pass, tries, tx.now().as_millis()],
            )?;
        }
        Decision::Resend => {
            db.execute(
                "UPDATE run_calls SET pass = ?4
                  WHERE run = ?1 AND epoch = ?2 AND n = ?3 AND state = 'started'",
                params![i(run.0), epoch, call.n, pass],
            )?;
        }
        Decision::TooMany(_) | Decision::Diverged(_) | Decision::Answer(_) => {}
    }
    Ok(decision)
}

/// Makes call `n` of `run`'s `epoch` `Done` with `outcome` and `result`,
/// at the transaction's time, which it returns: the script's clock.
///
/// # Errors
///
/// [`RunError::NotStarted`] unless the entry is `Started`: a `Done` one
/// never changes; SQLite failures.
pub fn complete(
    tx: &FleetTx<'_>,
    run: RunId,
    epoch: u32,
    n: u32,
    outcome: &Outcome,
    result: Option<&Value>,
) -> Result<Timestamp> {
    let (word, code, message) = match outcome {
        Outcome::Ok => ("ok", None, None),
        Outcome::Error { code, message } => ("error", Some(code), Some(message)),
    };
    let result = result.map(serde_json::to_string).transpose()?;
    let now = tx.now();
    let changed = tx.db().execute(
        "UPDATE run_calls SET state = 'done', outcome = ?4, error_code = ?5, error = ?6,
                result = ?7, ended_at = ?8
          WHERE run = ?1 AND epoch = ?2 AND n = ?3 AND state = 'started'",
        params![i(run.0), epoch, n, word, code, message, result, now.as_millis()],
    )?;
    if changed == 0 {
        return Err(RunError::NotStarted { run, n });
    }
    Ok(now)
}

/// Gives `child` (a fork of `parent` at call `at`) its epoch 1 journal:
/// [`fork`] of the parent's current epoch. Returns the number of calls
/// copied.
///
/// # Errors
///
/// [`RunError::NoRun`]; [`RunError::Fork`]; SQLite failures, among them
/// a child that already has a call 1.
pub fn copy_fork(tx: &FleetTx<'_>, parent: RunId, at: u32, child: RunId) -> Result<usize> {
    let db = tx.db();
    let parent_epoch = epoch(db, parent)?;
    epoch(db, child)?;
    let copy = fork(&journal(db, parent, parent_epoch)?, at, parent)?;
    for e in &copy {
        put(db, child, 1, e)?;
    }
    Ok(copy.len())
}

#[cfg(test)]
#[path = "runs_tests.rs"]
mod tests;
