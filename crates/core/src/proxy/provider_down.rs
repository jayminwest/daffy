//! `provider_down` (`fleetd/model-proxy.md`, "Provider down", O26): one
//! state per upstream whose calls are failing, and one fleet alert per
//! outage, not one per agent.
//!
//! The state comes from the forwarded calls: a call pinned to `u` that
//! ends in the upstream-down class starts (or refreshes) `u`'s outage,
//! and the next call pinned to `u` that answers ends it. [`sweep`] raises
//! one `provider_down` alert about the fleet when the outage is
//! `supervision.provider_down_after` old; the answering call acks that
//! alert with the recovery. The agents' own `upstream_down` alerts stay in
//! their logs; this state is the fleet's, one row per upstream.

use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

use super::calls::End;
use crate::fleet::supervision::acks;
use crate::fleet::supervision::status::Waiting;
use crate::fleet::{Actor, Alert, FleetDb, FleetTx, Result};
use crate::timefmt::{duration, rfc3339};
use crate::{Seq, Timestamp};

/// The code of the fleet's alert for an upstream outage.
pub const PROVIDER_DOWN: &str = "provider_down";

/// The statuses of the upstream-down class (`core/provider.md`, "Errors",
/// O26): 429, 500, 502-504 and 529, or a stream `error` event whatever the
/// status was.
#[must_use]
pub fn is_failure(status: Option<u16>, error: Option<&str>) -> bool {
    error.is_some() || matches!(status, Some(429 | 500 | 502..=504 | 529))
}

/// One open outage: upstream `upstream` has failed since `since`, for the
/// `agents` whose calls in it failed, whose last error is
/// `last_status`/`last_error`. `alert` is the fleet's `provider_down` row
/// once [`sweep`] raised it; a dashboard shows the outage and its agents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outage {
    pub upstream: String,
    pub since: Timestamp,
    pub alert: Option<Seq>,
    pub agents: Vec<String>,
    pub last_status: Option<u16>,
    pub last_error: Option<String>,
}

impl Outage {
    /// The newest failure as `<status> <error>` (`503 overloaded_error`),
    /// or what there is of it: `unknown` with neither.
    #[must_use]
    pub fn failure(&self) -> String {
        match (self.last_status, self.last_error.as_deref()) {
            (Some(status), Some(error)) => format!("{status} {error}"),
            (Some(status), None) => status.to_string(),
            (None, Some(error)) => error.to_owned(),
            (None, None) => "unknown".to_owned(),
        }
    }
}

/// The open outages, oldest first: the `provider_down` rows with the
/// agents that failed in each (`fleetd/model-proxy.md`, "Provider down").
/// The dashboard's waiting view reads them.
///
/// # Errors
///
/// SQLite failures.
pub fn outages(db: &Connection) -> rusqlite::Result<Vec<Outage>> {
    let mut stmt = db.prepare_cached(
        "SELECT upstream, since, alert_seq, last_status, last_error FROM provider_down
         ORDER BY since, upstream",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, Option<i64>>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, Option<String>>(4)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (upstream, since, alert, status, error) = row?;
        let since = Timestamp(since);
        out.push(Outage {
            agents: agents(db, &upstream, since)?,
            upstream,
            since,
            alert: alert.map(|s| Seq(u64::try_from(s).unwrap_or(0))),
            last_status: status.and_then(|s| u16::try_from(s).ok()),
            last_error: error,
        });
    }
    Ok(out)
}

/// The open outage of `upstream`, if any.
///
/// # Errors
///
/// SQLite failures.
pub fn open(db: &Connection, upstream: &str) -> rusqlite::Result<Option<Outage>> {
    Ok(outages(db)?.into_iter().find(|o| o.upstream == upstream))
}

/// Whether `upstream` is down now.
///
/// # Errors
///
/// SQLite failures.
pub fn is_down(db: &Connection, upstream: &str) -> rusqlite::Result<bool> {
    let found: Option<i64> = db
        .query_row("SELECT 1 FROM provider_down WHERE upstream = ?1", [upstream], |r| r.get(0))
        .optional()?;
    Ok(found.is_some())
}

/// The columns of an agent's newest `model_calls` row that [`waiting`] needs.
struct LastCall {
    pinned: Option<String>,
    upstream: Option<String>,
    status: Option<i64>,
    error: Option<String>,
    started_at: i64,
}

/// The wait of `agent` on a down upstream (`fleetd/supervision.md`, "Agent
/// status"): its last `model_calls` row is an upstream-down failure of the
/// upstream the call pinned, and the wait runs from that upstream's open
/// outage, or from the call's start when no row is open. `None` when the
/// last call has no pin, answered, failed another way, or answered from
/// another upstream than the pin: a wait does not fix those.
///
/// # Errors
///
/// SQLite failures.
pub fn waiting(db: &Connection, agent: &str) -> rusqlite::Result<Option<Waiting>> {
    let row: Option<LastCall> = db
        .query_row(
            "SELECT pinned, upstream, status, upstream_error, started_at FROM model_calls
             WHERE agent = ?1 ORDER BY started_at DESC, id DESC LIMIT 1",
            [agent],
            |r| {
                Ok(LastCall {
                    pinned: r.get(0)?,
                    upstream: r.get(1)?,
                    status: r.get(2)?,
                    error: r.get(3)?,
                    started_at: r.get(4)?,
                })
            },
        )
        .optional()?;
    let Some(LastCall { pinned: Some(pinned), upstream, status, error, started_at }) = row else {
        return Ok(None);
    };
    if upstream.is_some_and(|served| served != pinned) {
        return Ok(None);
    }
    let status = status.and_then(|s| u16::try_from(s).ok());
    if !is_failure(status, error.as_deref()) {
        return Ok(None);
    }
    let since = open(db, &pinned)?.map_or(Timestamp(started_at), |o| o.since);
    let tries: i64 = db.query_row(
        "SELECT COUNT(*) FROM model_calls WHERE agent = ?1 AND pinned = ?2 AND started_at >= ?3",
        params![agent, pinned, since.as_millis()],
        |r| r.get(0),
    )?;
    Ok(Some(Waiting { upstream: pinned, since, tries: u64::try_from(tries).unwrap_or(0) }))
}

/// Records the end of the call `id` in the transaction that writes its
/// row: a failure of the upstream-down class opens or refreshes the
/// outage of the call's pinned upstream; an answer ends it, acking its
/// alert with the recovery. A stream that broke (no status) changes
/// nothing, as it says nothing about the upstream.
///
/// # Errors
///
/// SQLite failures.
pub(super) fn note(tx: &mut FleetTx<'_>, id: i64, end: &End) -> Result<()> {
    let row: Option<(Option<String>, i64)> = tx
        .db()
        .query_row("SELECT pinned, started_at FROM model_calls WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let Some((Some(upstream), started_at)) = row else { return Ok(()) };
    let (status, error) = (end.status, end.meter.error.as_deref());
    if is_failure(status, error) {
        return down(tx, &upstream, Timestamp(started_at), status, error);
    }
    if status.is_some() {
        return answered(tx, &upstream);
    }
    Ok(())
}

/// Opens or refreshes the outage of `upstream`: the first failed call's
/// start is its `since`, and the newest failure is its last error.
fn down(
    tx: &FleetTx<'_>,
    upstream: &str,
    since: Timestamp,
    status: Option<u16>,
    error: Option<&str>,
) -> Result<()> {
    tx.db().execute(
        "INSERT INTO provider_down (upstream, since, last_status, last_error)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(upstream) DO UPDATE SET
           since = MIN(since, excluded.since),
           last_status = excluded.last_status,
           last_error = excluded.last_error",
        params![upstream, since.as_millis(), status.map(i64::from), error],
    )?;
    Ok(())
}

/// Ends the outage of `upstream`: acks its alert, if one was raised, with
/// the time and length of the outage, then clears the state.
fn answered(tx: &mut FleetTx<'_>, upstream: &str) -> Result<()> {
    let row: Option<(Option<i64>, i64)> = tx
        .db()
        .query_row(
            "SELECT alert_seq, since FROM provider_down WHERE upstream = ?1",
            [upstream],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((alert, since)) = row else { return Ok(()) };
    if let Some(seq) = alert {
        let seq = Seq(u64::try_from(seq).unwrap_or(0));
        let note = format!(
            "answered again at {} after {}",
            rfc3339(tx.now()),
            duration(tx.now().saturating_since(Timestamp(since)))
        );
        // A seq that is no `alert` row any more (a purge) needs no ack; the
        // outage still ends, and a SQLite failure still stops the write.
        let _ = acks::ack_in(tx, &[seq], &Actor::Fleetd, &note)?;
    }
    tx.db().execute("DELETE FROM provider_down WHERE upstream = ?1", [upstream])?;
    Ok(())
}

/// Raises the `provider_down` alert of each outage that is `after` old and
/// has none yet, in one transaction: the alert row and the outage's
/// `alert_seq` commit together, so a restart raises nothing again. Returns
/// the alert seqs it raised.
///
/// # Errors
///
/// SQLite failures.
pub fn sweep(db: &mut FleetDb, now: Timestamp, after: Duration) -> Result<Vec<Seq>> {
    db.transaction(|tx| {
        let rows: Vec<(String, i64, Option<i64>, Option<String>)> = {
            let mut stmt = tx.db().prepare(
                "SELECT upstream, since, last_status, last_error FROM provider_down
                 WHERE alert_seq IS NULL ORDER BY upstream",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut raised = Vec::new();
        for (upstream, since, status, error) in rows {
            let since = Timestamp(since);
            if now.saturating_since(since) < after {
                continue;
            }
            let text = text(
                tx.db(),
                &upstream,
                since,
                status.and_then(|s| u16::try_from(s).ok()),
                error.as_deref(),
            )?;
            let alert = Alert { code: PROVIDER_DOWN.into(), text, seq: None };
            let seq = tx.append(&Actor::Fleetd, None, &alert)?;
            let at = i64::try_from(seq.get()).unwrap_or(i64::MAX);
            tx.db().execute(
                "UPDATE provider_down SET alert_seq = ?2 WHERE upstream = ?1",
                params![upstream, at],
            )?;
            raised.push(seq);
        }
        Ok(raised)
    })
}

/// The alert's text: the upstream, its outage's start, the agents that
/// wait on it and its last error.
fn text(
    db: &Connection,
    upstream: &str,
    since: Timestamp,
    status: Option<u16>,
    error: Option<&str>,
) -> rusqlite::Result<String> {
    let agents = agents(db, upstream, since)?;
    let last = match (status, error) {
        (Some(status), Some(error)) => format!("{status} {error}"),
        (Some(status), None) => status.to_string(),
        (None, Some(error)) => error.to_owned(),
        (None, None) => "unknown".to_owned(),
    };
    Ok(format!(
        "upstream {upstream} has failed since {} for {} agents ({}). Last error: {last}. \
         The agents wait and go on by themselves.",
        rfc3339(since),
        agents.len(),
        agents.join(", ")
    ))
}

/// The agents whose call pinned to `upstream` failed since `since`, in the
/// order their first call started.
fn agents(db: &Connection, upstream: &str, since: Timestamp) -> rusqlite::Result<Vec<String>> {
    let mut stmt = db.prepare_cached(
        "SELECT agent FROM model_calls
         WHERE pinned = ?1 AND started_at >= ?2
           AND (upstream_error IS NOT NULL OR status IN (429, 500, 502, 503, 504, 529))
         GROUP BY agent ORDER BY MIN(started_at)",
    )?;
    let rows = stmt.query_map(params![upstream, since.as_millis()], |r| r.get(0))?;
    rows.collect()
}
