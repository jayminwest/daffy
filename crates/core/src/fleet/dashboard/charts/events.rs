//! The chart reads of fleetd's log: `fleet_events` per UTC day and kind,
//! the alerts by code and the time to their ack (`alert_acks`).

use rusqlite::{Connection, params};

use super::{Bucket, DaySeries, MINUTES, Window, bucket_of, bucketed, count, day_of, family_of};

/// The `fleet_events` rows of `window` per day, a series per actor family
/// (`operator`, `fleetd`, `agent`, `dashboard`: the part of `actor`
/// before `:`).
///
/// # Errors
///
/// SQLite failures.
pub fn events_days(db: &Connection, window: Window) -> rusqlite::Result<DaySeries> {
    let sql = format!(
        "SELECT {day}, {family}, COUNT(*) FROM fleet_events WHERE ts >= ?1 AND ts < ?2
         GROUP BY 1, 2",
        day = day_of("ts"),
        family = family_of("actor"),
    );
    let mut stmt = db.prepare_cached(&sql)?;
    let rows = stmt.query_map(params![window.since(), window.until()], |r| {
        Ok((r.get(0)?, r.get(1)?, count(r.get(2)?)))
    })?;
    Ok(DaySeries::from_rows(window, rows.collect::<rusqlite::Result<Vec<_>>>()?))
}

/// The `fleet_events` rows of `window` by kind, largest first (then by
/// name).
///
/// # Errors
///
/// SQLite failures.
pub fn events_by_kind(db: &Connection, window: Window) -> rusqlite::Result<Vec<(String, u64)>> {
    by_name(
        db,
        "SELECT kind, COUNT(*) FROM fleet_events WHERE ts >= ?1 AND ts < ?2
         GROUP BY 1 ORDER BY 2 DESC, 1",
        window,
    )
}

/// The `alert` rows raised in `window` by code (the alert's kind),
/// largest first (then by code).
///
/// # Errors
///
/// SQLite failures.
pub fn alerts_by_kind(db: &Connection, window: Window) -> rusqlite::Result<Vec<(String, u64)>> {
    by_name(
        db,
        "SELECT COALESCE(json_extract(payload, '$.code'), ''), COUNT(*) FROM fleet_events
         WHERE kind = 'alert' AND ts >= ?1 AND ts < ?2 GROUP BY 1 ORDER BY 2 DESC, 1",
        window,
    )
}

fn by_name(db: &Connection, sql: &str, window: Window) -> rusqlite::Result<Vec<(String, u64)>> {
    let mut stmt = db.prepare_cached(sql)?;
    let rows = stmt.query_map(params![window.since(), window.until()], |r| {
        Ok((r.get(0)?, count(r.get(1)?)))
    })?;
    rows.collect()
}

/// The alerts raised in `window` and acknowledged, by the time from the
/// alert to its ack: every bucket, in order, zero when none. An ack
/// before its alert (a clock that went back) is under a minute.
///
/// # Errors
///
/// SQLite failures.
pub fn ack_times(db: &Connection, window: Window) -> rusqlite::Result<Vec<Bucket>> {
    let sql = format!(
        "SELECT {bucket}, COUNT(*) FROM fleet_events e JOIN alert_acks a ON a.alert_seq = e.seq
         WHERE e.kind = 'alert' AND e.ts >= ?1 AND e.ts < ?2 GROUP BY 1",
        bucket = bucket_of("a.at - e.ts", &MINUTES),
    );
    bucketed(db, &sql, params![window.since(), window.until()], &MINUTES)
}
