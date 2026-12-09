//! The chart reads of a replica's inbox: items per UTC day by source and
//! by weekday and hour (the `inbox` projection), the items that wait by
//! age, and the wake decisions with the delay to delivery.

use std::path::Path;

use rusqlite::{Connection, params};

use super::{
    Bucket, DAY_MS, DaySeries, Edges, MINUTES, Series, Window, bucket_of, bucketed, count, day_of,
    each_replica, family_of,
};
use crate::Timestamp;
use crate::fleet::Result;

/// The delay from an item's receipt to its delivery: seconds to days.
const DELAYS: [(&str, Option<i64>); 6] = [
    ("< 10s", Some(10_000)),
    ("10s-1m", Some(60_000)),
    ("1m-10m", Some(600_000)),
    ("10m-1h", Some(3_600_000)),
    ("1h-1d", Some(DAY_MS)),
    ("1d+", None),
];

/// The `inbox_received` items of the replica `db` in `window` per day, a
/// series per source family (`cli`, `slack`, `timer`, ...: the part of
/// the source before `:`), from its `inbox` projection: one row per item
/// with its receipt time.
///
/// # Errors
///
/// SQLite failures.
pub fn inbox_days(db: &Connection, window: Window) -> rusqlite::Result<DaySeries> {
    let sql = format!(
        "SELECT {day}, {family}, COUNT(*) FROM inbox WHERE received >= ?1 AND received < ?2
         GROUP BY 1, 2",
        day = day_of("received"),
        family = family_of("source"),
    );
    let mut stmt = db.prepare_cached(&sql)?;
    let rows = stmt.query_map(params![window.since(), window.until()], |r| {
        Ok((r.get(0)?, r.get(1)?, count(r.get(2)?)))
    })?;
    Ok(DaySeries::from_rows(window, rows.collect::<rusqlite::Result<Vec<_>>>()?))
}

/// [`inbox_days`] summed over every agent in `agents` of `db`
/// (`fleet.db`), from the replicas under fleetd's data directory `data`.
/// An agent with no replica yet adds nothing.
///
/// # Errors
///
/// SQLite failures of `fleet.db` or of a replica.
pub fn fleet_inbox_days(db: &Connection, data: &Path, window: Window) -> Result<DaySeries> {
    let mut rows = Vec::new();
    each_replica(db, data, |_, conn| {
        for s in inbox_days(conn, window)?.series {
            let days = window.days().zip(s.values).filter(|(_, n)| *n > 0);
            rows.extend(days.map(|(d, n)| (d.0, s.name.clone(), n)));
        }
        Ok(())
    })?;
    Ok(DaySeries::from_rows(window, rows))
}

impl DaySeries {
    /// The series named `name`; `None` when it has no count.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Series> {
        self.series.iter().find(|s| s.name == name)
    }
}

/// An age bucket of the items that wait, by state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgeBucket {
    /// `< 1m`, `1m-10m`, ...: the column's x label.
    pub label: &'static str,
    /// The items younger than this and at least the bucket before's age.
    pub under_ms: Option<i64>,
    pub pending: u64,
    pub deferred: u64,
}

/// The items of the replica `db` that wait at `now` (`pending` or
/// `deferred`) by their age, the time since their receipt: under 1
/// minute, 10 minutes, 1 hour, 6 hours, 1 day, and longer, in order, zero
/// when none. It
/// reads the `inbox_status` index; the range does not apply (a chart of
/// now).
///
/// # Errors
///
/// SQLite failures.
pub fn waiting_by_age(db: &Connection, now: Timestamp) -> rusqlite::Result<Vec<AgeBucket>> {
    let mut out = ages(&MINUTES);
    let sql = format!(
        "SELECT {bucket}, status, COUNT(*) FROM inbox
         WHERE status IN ('pending', 'deferred') GROUP BY 1, 2",
        bucket = bucket_of("?1 - received", &MINUTES),
    );
    let mut stmt = db.prepare_cached(&sql)?;
    let mut rows = stmt.query(params![now.as_millis()])?;
    while let Some(r) = rows.next()? {
        let i = usize::try_from(r.get::<_, i64>(0)?).unwrap_or(0).min(out.len() - 1);
        let n = count(r.get(2)?);
        match r.get::<_, String>(1)?.as_str() {
            "deferred" => out[i].deferred += n,
            _ => out[i].pending += n,
        }
    }
    Ok(out)
}

fn ages(edges: &Edges) -> Vec<AgeBucket> {
    let bucket = |&(label, under_ms): &(&'static str, Option<i64>)| AgeBucket {
        label,
        under_ms,
        pending: 0,
        deferred: 0,
    };
    edges.iter().map(bucket).collect()
}

/// [`waiting_by_age`] summed over every agent of `db` (`fleet.db`), from
/// the replicas under fleetd's data directory `data`.
///
/// # Errors
///
/// SQLite failures of `fleet.db` or of a replica.
pub fn fleet_waiting_by_age(
    db: &Connection,
    data: &Path,
    now: Timestamp,
) -> Result<Vec<AgeBucket>> {
    let mut out = ages(&MINUTES);
    each_replica(db, data, |_, conn| {
        for (sum, b) in out.iter_mut().zip(waiting_by_age(conn, now)?) {
            sum.pending += b.pending;
            sum.deferred += b.deferred;
        }
        Ok(())
    })?;
    Ok(out)
}

/// The Trigger page's wake decisions, all time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeDecisions {
    /// The `wake_decided` events by verdict.
    pub wake: u64,
    pub defer: u64,
    pub drop: u64,
    /// The delivered items by the time from their `inbox_received` to
    /// their `inbox_delivered`: under 10 seconds, 1 minute, 10 minutes,
    /// 1 hour, 1 day, and longer.
    pub delays: Vec<Bucket>,
}

/// The wake decisions of the replica `db` ([`WakeDecisions`]), from its
/// `wake_decided` events (by the `events_kind` index) and its `inbox`
/// projection's delivered items.
///
/// # Errors
///
/// SQLite failures.
pub fn wake_decisions(db: &Connection) -> rusqlite::Result<WakeDecisions> {
    let mut out = WakeDecisions { wake: 0, defer: 0, drop: 0, delays: Vec::new() };
    let mut stmt = db.prepare_cached(
        "SELECT json_extract(payload, '$.verdict'), COUNT(*) FROM events
         WHERE kind = 'wake_decided' GROUP BY 1",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let n = count(r.get(1)?);
        match r.get::<_, Option<String>>(0)?.as_deref() {
            Some("wake") => out.wake += n,
            Some("defer") => out.defer += n,
            Some("drop") => out.drop += n,
            _ => {}
        }
    }
    let sql = format!(
        "SELECT {bucket}, COUNT(*) FROM inbox i JOIN events d ON d.seq = i.delivered_seq
         WHERE i.status = 'delivered' GROUP BY 1",
        bucket = bucket_of("d.ts - i.received", &DELAYS),
    );
    out.delays = bucketed(db, &sql, [], &DELAYS)?;
    Ok(out)
}

/// The `inbox_received` items of the replica `db` in `window` by UTC
/// weekday (`[0]` is Monday) and hour (`[w][0]` is 00:00 to 01:00).
///
/// # Errors
///
/// SQLite failures.
pub fn arrivals(db: &Connection, window: Window) -> rusqlite::Result<[[u64; 24]; 7]> {
    // 1970-01-01, day 0, was a Thursday: Monday is day 4.
    let sql = format!(
        "SELECT ((({day} + 3) % 7) + 7) % 7, (((received % {DAY_MS}) + {DAY_MS}) % {DAY_MS}) / 3600000,
                COUNT(*)
         FROM inbox WHERE received >= ?1 AND received < ?2 GROUP BY 1, 2",
        day = day_of("received"),
    );
    let mut out = [[0; 24]; 7];
    let mut stmt = db.prepare_cached(&sql)?;
    let mut rows = stmt.query(params![window.since(), window.until()])?;
    while let Some(r) = rows.next()? {
        let w = usize::try_from(r.get::<_, i64>(0)?).unwrap_or(0).min(6);
        let h = usize::try_from(r.get::<_, i64>(1)?).unwrap_or(0).min(23);
        out[w][h] += count(r.get(2)?);
    }
    Ok(out)
}
