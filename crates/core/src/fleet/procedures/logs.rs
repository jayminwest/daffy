//! A run's console lines (`fleetd/procedures.md`, "Tables": `run_logs`;
//! `core/procedure.md`, "Logs"): the one write of `POST /v1/proc/logs`
//! and the reads behind `daffy proc logs`.
//!
//! A line is stored only from the run's current pass ([`append`] checks it
//! as any runner request does), cut at [`MAX_LINE`] bytes, numbered `seq`
//! 1, 2, ... per run. Retention is not designed yet (daffy-c62306): a run
//! keeps at most [`MAX_LINES`] lines; after that one marker line says so
//! and the rest are dropped. Nothing deletes a run's lines.

use rusqlite::{Connection, Row, params};
use serde::Serialize;

use super::runner::current;
use super::store::transaction;
use super::{ProcedureError, run};
use crate::Timestamp;
use crate::fleet::{FleetDb, Schema};
use crate::procedure::journal::RunId;
use crate::procedure::passes;
use crate::procedure::wire::{LogLine, cut_line};

type Result<T> = std::result::Result<T, ProcedureError>;

/// `run_logs`. Never rename `run_logs`.
pub const SCHEMA: Schema = Schema {
    feature: "run_logs",
    migrations: &[
        // 1: each run's console lines.
        "CREATE TABLE run_logs (
           run    INTEGER NOT NULL REFERENCES runs(id),
           seq    INTEGER NOT NULL,
           pass   INTEGER NOT NULL,
           after  INTEGER NOT NULL,
           ts     INTEGER NOT NULL,
           stream TEXT    NOT NULL,
           line   TEXT    NOT NULL,
           PRIMARY KEY (run, seq)
         );",
    ],
};

/// The most lines a run keeps, its cut marker included.
pub const MAX_LINES: u64 = 10_000;

/// The last line of a run whose log reached [`MAX_LINES`].
pub const CUT: &str = "[daffy: the log reached 10000 lines; later lines are dropped]";

/// One stored line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogRow {
    pub seq: u64,
    pub pass: u32,
    /// Calls answered when it was written.
    pub after: u32,
    pub ts: Timestamp,
    /// `out` or `err`.
    pub stream: String,
    pub line: String,
}

fn i(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// `POST /v1/proc/logs`: stores `lines` from `run`'s `pass` (the caller's,
/// whatever a line says) and counts as its heartbeat. A stream that is not
/// `err` is `out`.
///
/// # Errors
///
/// `stale_pass` and `run_ended` as any runner request; SQLite failures.
pub fn append(db: &mut FleetDb, run: RunId, pass: u32, lines: &[LogLine]) -> Result<()> {
    transaction(db, |tx| {
        current(tx.db(), run, pass)?;
        passes::beat(tx, run, pass, "")?;
        let ts = tx.now().as_millis();
        let db = tx.db();
        let mut seq: u64 = db
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM run_logs WHERE run = ?1",
                [i(run.0)],
                |r| r.get::<_, i64>(0),
            )?
            .try_into()
            .unwrap_or(0);
        let mut put = db.prepare_cached(
            "INSERT INTO run_logs (run, seq, pass, after, ts, stream, line)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for l in lines {
            if seq >= MAX_LINES {
                break;
            }
            seq += 1;
            let (stream, line) = if seq == MAX_LINES {
                ("err", CUT)
            } else {
                (if l.stream == "err" { "err" } else { "out" }, cut_line(&l.line))
            };
            put.execute(params![i(run.0), i(seq), pass, l.after, ts, stream, line])?;
        }
        Ok(())
    })
}

fn decode(r: &Row<'_>) -> rusqlite::Result<LogRow> {
    Ok(LogRow {
        seq: u64::try_from(r.get::<_, i64>(0)?).unwrap_or(0),
        pass: r.get(1)?,
        after: r.get(2)?,
        ts: Timestamp(r.get(3)?),
        stream: r.get(4)?,
        line: r.get(5)?,
    })
}

/// `run`'s lines after `seq` `after`, at most `limit`, oldest first.
///
/// # Errors
///
/// [`ProcedureError::NoRun`]; SQLite failures.
pub fn lines(db: &Connection, run: u64, after: u64, limit: usize) -> Result<Vec<LogRow>> {
    self::run(db, run)?;
    let mut stmt = db.prepare_cached(
        "SELECT seq, pass, after, ts, stream, line FROM run_logs
          WHERE run = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
    )?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = stmt.query_map(params![i(run), i(after), limit], decode)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// `run`'s newest `limit` lines, oldest first: the dashboard's run page.
///
/// # Errors
///
/// [`ProcedureError::NoRun`]; SQLite failures.
pub fn tail(db: &Connection, run: u64, limit: usize) -> Result<Vec<LogRow>> {
    self::run(db, run)?;
    let mut stmt = db.prepare_cached(
        "SELECT seq, pass, after, ts, stream, line FROM run_logs
          WHERE run = ?1 ORDER BY seq DESC LIMIT ?2",
    )?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = stmt.query_map(params![i(run), limit], decode)?;
    let mut rows: Vec<LogRow> = rows.collect::<rusqlite::Result<_>>()?;
    rows.reverse();
    Ok(rows)
}

#[cfg(test)]
#[path = "logs_tests.rs"]
mod tests;
