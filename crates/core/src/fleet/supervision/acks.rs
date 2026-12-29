//! Open and acknowledged alerts (`fleetd/dashboard.md`, "Alerts"). An
//! alert is open until it has an `alert_acks` row. An ack changes nothing
//! in an agent. A new alert with the same code is a new row, so it is open
//! again.
//!
//! - [`ack`]: `alert_acked` and the `alert_acks` row of each alert.
//! - [`ack_code`]: as [`ack`], of every open alert with one code.
//! - [`open`]: the alerts with no ack, of one agent or of all.
//! - [`outage_open`]: whether a fleet outage alert is open: the one alert a
//!   per-agent outage folds under (daffy-3666cd).
//! - [`acks`]: each ack from a seq on, for a list of alert rows.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::SupError;
use crate::fleet::{Actor, Alert, FleetDb, FleetKind, FleetTx, Result};
use crate::{Seq, Timestamp};

/// The code of fleetd's fleet alert for an outage of the exe.dev
/// integration: the one alert a per-agent outage folds under
/// (daffy-3666cd).
pub const OUTAGE: &str = "exe_api_down";

/// The code of the fleet alert for every watched agent silent at once
/// (daffy-3666cd).
pub const FLEET_SILENT: &str = "fleet_silent";

/// The per-agent codes an open fleet outage alert ([`OUTAGE`],
/// [`FLEET_SILENT`]) folds under it: recorded but not pushed
/// (daffy-3666cd).
pub const FOLDED: [&str; 3] = ["agent_down", "replication_lag", "channel_down"];

/// Kind `alert_acked`: the operator acknowledged the `alert` row
/// `alert_seq`. The row's `agent` is the alert's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertAcked {
    pub alert_seq: Seq,
    pub note: String,
}

impl FleetKind for AlertAcked {
    const KIND: &'static str = "alert_acked";
    const V: u32 = 1;
}

/// One `alert_acks` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ack {
    pub at: Timestamp,
    /// The actor (`operator`, `dashboard:<email>`).
    pub by: String,
    pub note: String,
}

/// One open alert: an `alert` row with no ack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Open {
    pub seq: Seq,
    pub ts: Timestamp,
    /// `fleetd`, or `agent:<name>` for a replica's alert.
    pub actor: String,
    /// The agent it is about; `None` for the fleet.
    pub agent: Option<String>,
    pub alert: Alert,
}

fn i64_of(seq: Seq) -> i64 {
    i64::try_from(seq.get()).unwrap_or(i64::MAX)
}

fn seq_of(n: i64) -> Seq {
    Seq(u64::try_from(n).unwrap_or(0))
}

/// Acknowledges the `alert` rows `seqs` by `by`, with `note`: per alert
/// not acked yet, `alert_acked` then its `alert_acks` row, all in one
/// transaction. Returns the seqs it acked; one acked already is left as
/// it is.
///
/// # Errors
///
/// [`SupError::NoAlert`] for a seq that is no `alert` row: nothing is
/// written. SQLite failures.
pub fn ack(db: &mut FleetDb, seqs: &[Seq], by: &Actor, note: &str) -> Result<Vec<Seq>, SupError> {
    db.transaction(|tx| ack_in(tx, seqs, by, note))?
}

/// As [`ack`], of every open alert with `code` about `agent` (or the fleet,
/// `None`): for a source that sees its condition end. Returns the seqs it
/// acked, none when no such alert was open.
///
/// # Errors
///
/// SQLite failures.
pub fn ack_code(
    db: &mut FleetDb,
    agent: Option<&str>,
    code: &str,
    by: &Actor,
    note: &str,
) -> Result<Vec<Seq>, SupError> {
    let seqs: Vec<Seq> = open(db.db(), agent)?
        .into_iter()
        .filter(|o| o.agent.as_deref() == agent && o.alert.code == code)
        .map(|o| o.seq)
        .collect();
    if seqs.is_empty() {
        return Ok(seqs);
    }
    db.transaction(|tx| ack_in(tx, &seqs, by, note))?
}

/// As [`ack`], in `tx`. Every seq is checked before the first write, so a
/// refusal (the inner `Err`) has written nothing.
pub(crate) fn ack_in(
    tx: &mut FleetTx<'_>,
    seqs: &[Seq],
    by: &Actor,
    note: &str,
) -> Result<Result<Vec<Seq>, SupError>> {
    let mut found = Vec::new();
    for &seq in seqs {
        let row: Option<Option<String>> = tx
            .db()
            .query_row(
                "SELECT agent FROM fleet_events WHERE seq = ?1 AND kind = 'alert'",
                [i64_of(seq)],
                |r| r.get(0),
            )
            .optional()?;
        let Some(agent) = row else { return Ok(Err(SupError::NoAlert { seq: seq.get() })) };
        if !found.iter().any(|(s, _)| *s == seq) && !acked(tx.db(), seq)? {
            found.push((seq, agent));
        }
    }
    for (seq, agent) in &found {
        let payload = AlertAcked { alert_seq: *seq, note: note.into() };
        tx.append(by, agent.as_deref(), &payload)?;
        tx.db().execute(
            "INSERT INTO alert_acks (alert_seq, at, by, note) VALUES (?1, ?2, ?3, ?4)",
            params![i64_of(*seq), tx.now().as_millis(), by.to_string(), note],
        )?;
    }
    Ok(Ok(found.into_iter().map(|(seq, _)| seq).collect()))
}

fn acked(db: &Connection, seq: Seq) -> Result<bool> {
    let found: Option<i64> = db
        .query_row("SELECT 1 FROM alert_acks WHERE alert_seq = ?1", [i64_of(seq)], |r| r.get(0))
        .optional()?;
    Ok(found.is_some())
}

/// The open alerts, oldest first: of `agent` and of its children's paths
/// (`<agent>/…`, daffy-8771), or of every agent and the fleet (`None`).
///
/// The children are the half-open range `[?1 || '/', ?1 || '0')` (`'0'` is
/// the byte after `'/'`), which holds exactly the paths that start with
/// `<agent>/` and lets SQLite read them from `fleet_events_agent`
/// (daffy-215b1a); a `substr()` match scans.
///
/// # Errors
///
/// SQLite failures; a payload that does not decode.
pub fn open(db: &Connection, agent: Option<&str>) -> Result<Vec<Open>> {
    let mut stmt = db.prepare_cached(
        "SELECT e.seq, e.ts, e.actor, e.agent, e.payload FROM fleet_events e
         WHERE e.kind = 'alert'
           AND (?1 IS NULL OR e.agent = ?1 OR (e.agent >= ?1 || '/' AND e.agent < ?1 || '0'))
         AND NOT EXISTS (SELECT 1 FROM alert_acks a WHERE a.alert_seq = e.seq)
         ORDER BY e.seq",
    )?;
    let rows = stmt.query_map([agent], |r| {
        Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, String>(4)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (seq, ts, actor, agent, payload) = row?;
        let alert = decode(seq, &payload)?;
        out.push(Open { seq: seq_of(seq), ts: Timestamp(ts), actor, agent, alert });
    }
    Ok(out)
}

/// Whether a fleet outage alert is open: `exe_api_down`, or `fleet_silent`
/// while every watched agent is down. While one is, an agent's
/// `agent_down`, `replication_lag` and `channel_down` are recorded but not
/// pushed: one outage is one push (daffy-3666cd).
///
/// # Errors
///
/// SQLite failures.
pub fn outage_open(db: &Connection) -> Result<bool> {
    let found: Option<i64> = db
        .query_row(
            "SELECT 1 FROM fleet_events e
             WHERE e.kind = 'alert' AND e.agent IS NULL
               AND json_extract(e.payload, '$.code') IN (?1, ?2)
               AND NOT EXISTS (SELECT 1 FROM alert_acks a WHERE a.alert_seq = e.seq)
             LIMIT 1",
            params![OUTAGE, FLEET_SILENT],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Whether an alert of `agent` with `code` folds under an open fleet outage
/// alert (`daffy-3666cd`).
///
/// # Errors
///
/// SQLite failures.
pub fn folded_by_outage(db: &Connection, agent: Option<&str>, code: &str) -> Result<bool> {
    if agent.is_none() || !FOLDED.contains(&code) {
        return Ok(false);
    }
    outage_open(db)
}

fn decode(seq: i64, payload: &str) -> Result<Alert> {
    serde_json::from_str(payload).map_err(|e| crate::fleet::FleetError::Storage {
        detail: format!("fleet event {seq}: alert: {e}"),
    })
}

/// The ack of each alert row from `from` on that has one.
///
/// # Errors
///
/// SQLite failures.
pub fn acks(db: &Connection, from: Seq) -> Result<BTreeMap<Seq, Ack>> {
    let mut stmt = db.prepare_cached(
        "SELECT alert_seq, at, by, note FROM alert_acks WHERE alert_seq >= ?1 ORDER BY alert_seq",
    )?;
    let rows = stmt.query_map([i64_of(from)], |r| {
        let ack = Ack { at: Timestamp(r.get(1)?), by: r.get(2)?, note: r.get(3)? };
        Ok((seq_of(r.get(0)?), ack))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
