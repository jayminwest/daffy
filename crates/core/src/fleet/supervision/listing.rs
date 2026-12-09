//! The alert rows the operator reads (`fleetd/supervision.md`, "Alerts
//! to the operator"): one read for `daffy fleet alerts` and the
//! dashboard's Alerts page. A procedure run's push (a `proc_push` row,
//! `fleet::procedures::notify::ProcPush`) is listed with the `alert`
//! rows, as the pusher walks them, so its delivery shows too
//! (daffy-e0d2d1). A push has no ack: it is never open.

use rusqlite::{Connection, params};

use super::super::procedures::notify::ProcPush;
use super::super::{Alert, FleetError, FleetKind, Result};
use super::acks::{self, Ack};
use super::alerts::{self, Delivery};
use crate::procedure::journal::RunId;
use crate::{Seq, Timestamp};

/// Which rows: those from `since` on (alerts and pushes), and with
/// `open` every open alert of any age; at most `limit` from `since`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Which {
    pub since: Option<Timestamp>,
    pub open: bool,
    pub limit: u32,
}

/// A run's push, beside the row's fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Push {
    pub procedure: String,
    pub run: RunId,
    /// `daffy proc <name>: <status>`, the push's title.
    pub title: String,
}

/// One row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub seq: Seq,
    pub ts: Timestamp,
    pub actor: String,
    /// The agent or child path, `None` for the fleet; a push's
    /// `proc:<name>`, its key of `alert_quiet`.
    pub agent: Option<String>,
    /// The alert code, or the run's status for a push.
    pub code: String,
    /// The alert text, or the push's body.
    pub text: String,
    /// The replica's `alert_raised` seq of an agent's alert.
    pub agent_seq: Option<Seq>,
    /// `Some` for a `proc_push` row.
    pub push: Option<Push>,
    pub delivery: Delivery,
    /// The ack of an alert; always `None` for a push.
    pub acked: Option<Ack>,
}

impl Row {
    /// An alert with no ack. A push is never open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.push.is_none() && self.acked.is_none()
    }

    /// `alert` or `proc_push`.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        if self.push.is_some() { ProcPush::KIND } else { Alert::KIND }
    }
}

/// The rows of `which`, oldest first, each with its delivery and ack.
///
/// # Errors
///
/// SQLite failures; a payload that does not decode.
pub fn rows(db: &Connection, which: Which) -> Result<Vec<Row>> {
    let mut rows = match which.since {
        Some(since) => recent(db, since, which.limit)?,
        None => Vec::new(),
    };
    if which.open {
        for o in acks::open(db, None)? {
            if !rows.iter().any(|r| r.seq == o.seq) {
                rows.push(alert(o.seq, o.ts, o.actor, o.agent, o.alert));
            }
        }
        rows.sort_by_key(|r| r.seq);
    }
    let from = rows.first().map_or(Seq(u64::MAX), |r| r.seq);
    let mut sent = alerts::deliveries(db, from)?;
    let mut acked = acks::acks(db, from)?;
    for r in &mut rows {
        r.delivery = sent.remove(&r.seq).unwrap_or(Delivery::PENDING);
        r.acked = if r.push.is_none() { acked.remove(&r.seq) } else { None };
    }
    Ok(rows)
}

fn alert(seq: Seq, ts: Timestamp, actor: String, agent: Option<String>, a: Alert) -> Row {
    Row {
        seq,
        ts,
        actor,
        agent,
        code: a.code,
        text: a.text,
        agent_seq: a.seq,
        push: None,
        delivery: Delivery::PENDING,
        acked: None,
    }
}

/// The `alert` and `proc_push` rows from `since` on, at most `limit`.
fn recent(db: &Connection, since: Timestamp, limit: u32) -> Result<Vec<Row>> {
    let mut stmt = db.prepare_cached(
        "SELECT seq, ts, kind, actor, agent, payload FROM fleet_events
         WHERE kind IN ('alert', 'proc_push') AND ts >= ?1 ORDER BY seq LIMIT ?2",
    )?;
    let found = stmt.query_map(params![since.as_millis(), limit], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, String>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in found {
        let (seq, ts, kind, actor, agent, payload) = row?;
        let bad = |e: serde_json::Error| FleetError::Storage {
            detail: format!("fleet event {seq}: {kind}: {e}"),
        };
        let (seq, ts) = (Seq(u64::try_from(seq).unwrap_or(0)), Timestamp(ts));
        if kind == ProcPush::KIND {
            let p: ProcPush = serde_json::from_str(&payload).map_err(bad)?;
            let mut r = alert(
                seq,
                ts,
                actor,
                Some(format!("proc:{}", p.procedure)),
                Alert { code: p.status, text: p.body, seq: None },
            );
            r.push = Some(Push { procedure: p.procedure, run: p.run, title: p.title });
            out.push(r);
        } else {
            out.push(alert(seq, ts, actor, agent, serde_json::from_str(&payload).map_err(bad)?));
        }
    }
    Ok(out)
}
