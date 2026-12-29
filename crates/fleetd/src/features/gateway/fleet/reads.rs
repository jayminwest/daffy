//! The fleet's alerts and events as `fleet.alerts` and `fleet.events` read
//! them (`fleetd/fleet-tools.md`, "Tools"): the open alerts of
//! `acks::open`, the `alert` rows since a time, and the readable
//! `fleet_events` rows after a seq. The alerts are newest first, the
//! events oldest first, each bounded by the call's `limit`. A read adds no
//! `fleet_events` row and changes nothing ("Invariants" 1).

use daffy_core::control::ErrorBody;
use daffy_core::fleet::gateway::builtin::Since;
use daffy_core::fleet::supervision as sup;
use daffy_core::fleet::supervision::acks::Ack;
use daffy_core::fleet::supervision::alerts::Delivery;
use daffy_core::fleet::{Alert, FleetError};
use daffy_core::{Seq, Timestamp};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::known;
use crate::fleet::error_body;
use crate::{Fleet, blocking};

/// `fleet.alerts`: the open alerts of any age, or the alerts since a time
/// with `open: false`.
pub(super) async fn alerts(
    fleet: &Fleet,
    open: bool,
    since: Since,
    agent: Option<String>,
    limit: u64,
) -> Result<Value, ErrorBody> {
    let f = fleet.clone();
    let now = fleet.clock().now();
    blocking(move || {
        check_agent(&f, agent.as_deref())?;
        let db = f.reader().map_err(|e| error_body(&e))?;
        if open {
            open_alerts(db.db(), agent.as_deref(), limit).map_err(|e| error_body(&e))
        } else {
            since_alerts(db.db(), since.before(now), agent.as_deref(), limit)
                .map_err(|e| error_body(&e))
        }
    })
    .await
}

/// `fleet.events`: the readable events after `after`, oldest first.
pub(super) async fn events(
    fleet: &Fleet,
    agent: Option<String>,
    after: u64,
    kinds: Vec<String>,
    limit: u64,
) -> Result<Value, ErrorBody> {
    let f = fleet.clone();
    blocking(move || {
        check_agent(&f, agent.as_deref())?;
        let db = f.reader().map_err(|e| error_body(&e))?;
        events_of(db.db(), agent.as_deref(), after, &kinds, limit).map_err(|e| error_body(&e))
    })
    .await
}

/// The agent of a filter, which must exist: a child path checks its root,
/// as `fleet.status` does.
fn check_agent(fleet: &Fleet, agent: Option<&str>) -> Result<(), ErrorBody> {
    match agent {
        Some(name) => known(fleet, name.split('/').next().unwrap_or(name)),
        None => Ok(()),
    }
}

/// The open alerts, newest first, at most `limit`, and whether more were
/// there: each of `acks::open` with its delivery.
fn open_alerts(db: &Connection, agent: Option<&str>, limit: u64) -> Result<Value, FleetError> {
    let mut rows = sup::acks::open(db, agent)?;
    rows.reverse();
    let more = rows.len() as u64 > limit;
    rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    let from = rows.last().map_or(Seq(u64::MAX), |o| o.seq);
    let mut sent = sup::alerts::deliveries(db, from)?;
    let alerts: Vec<Value> = rows
        .iter()
        .map(|o| {
            let delivery = sent.remove(&o.seq).unwrap_or(Delivery::PENDING);
            alert(o.seq, o.ts, o.agent.as_deref(), &o.alert, &delivery, None)
        })
        .collect();
    Ok(json!({ "alerts": alerts, "more": more }))
}

/// The alerts since `since`, acked ones too, newest first, at most
/// `limit`, and whether more were there.
fn since_alerts(
    db: &Connection,
    since: Timestamp,
    agent: Option<&str>,
    limit: u64,
) -> Result<Value, FleetError> {
    let want = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
    let mut stmt = db.prepare_cached(
        "SELECT seq, ts, agent, payload FROM fleet_events
         WHERE kind = 'alert' AND ts >= ?1
           AND (?2 IS NULL OR agent = ?2 OR (agent >= ?2 || '/' AND agent < ?2 || '0'))
         ORDER BY seq DESC LIMIT ?3",
    )?;
    let found = stmt.query_map(params![since.as_millis(), agent, want], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut rows = Vec::new();
    for row in found {
        let (seq, ts, agent, payload) = row?;
        let raised = decode(seq, &payload)?;
        rows.push((Seq(u64::try_from(seq).unwrap_or(0)), Timestamp(ts), agent, raised));
    }
    let more = rows.len() as u64 > limit;
    rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    let from = rows.last().map_or(Seq(u64::MAX), |(seq, ..)| *seq);
    let mut sent = sup::alerts::deliveries(db, from)?;
    let acks = sup::acks::acks(db, from)?;
    let alerts: Vec<Value> = rows
        .iter()
        .map(|(seq, ts, agent, row)| {
            let delivery = sent.remove(seq).unwrap_or(Delivery::PENDING);
            alert(*seq, *ts, agent.as_deref(), row, &delivery, acks.get(seq))
        })
        .collect();
    Ok(json!({ "alerts": alerts, "more": more }))
}

/// One `Alert` of an answer: `delivery` its push's state, `acked` its ack
/// or `null` while it is open.
fn alert(
    seq: Seq,
    raised_at: Timestamp,
    agent: Option<&str>,
    row: &Alert,
    delivery: &Delivery,
    acked: Option<&Ack>,
) -> Value {
    json!({
        "seq": seq,
        "raised_at": raised_at,
        "agent": agent,
        "code": row.code,
        "text": row.text,
        "delivery": delivery.state.as_str(),
        "acked": acked.map(|a| json!({ "at": a.at, "by": a.by, "note": a.note })),
    })
}

/// The readable events after `after`, oldest first, at most `limit`, and
/// the seq of the last one (`after` when none came).
fn events_of(
    db: &Connection,
    agent: Option<&str>,
    after: u64,
    kinds: &[String],
    limit: u64,
) -> Result<Value, FleetError> {
    let kinds = serde_json::to_string(kinds).unwrap_or_else(|_| "[]".to_owned());
    let after = i64::try_from(after).unwrap_or(i64::MAX);
    let want = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = db.prepare_cached(
        "SELECT seq, ts, kind, actor, agent, payload FROM fleet_events
         WHERE seq > ?1 AND kind IN (SELECT value FROM json_each(?2))
           AND (?3 IS NULL OR agent = ?3) ORDER BY seq LIMIT ?4",
    )?;
    let found = stmt.query_map(params![after, kinds, agent, want], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, String>(5)?,
        ))
    })?;
    let mut events = Vec::new();
    let mut last = after;
    for row in found {
        let (seq, ts, kind, actor, agent, payload) = row?;
        last = seq;
        let payload: Value = serde_json::from_str(&payload).unwrap_or(Value::String(payload));
        events.push(json!({
            "seq": seq, "at": ts, "kind": kind, "actor": actor, "agent": agent,
            "payload": payload,
        }));
    }
    Ok(json!({ "events": events, "last_seq": last }))
}

/// The `alert` payload of `seq`.
fn decode(seq: i64, payload: &str) -> Result<Alert, FleetError> {
    serde_json::from_str(payload)
        .map_err(|e| FleetError::Storage { detail: format!("fleet event {seq}: alert: {e}") })
}
