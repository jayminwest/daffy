//! The schedule trigger (`fleetd/procedures.md`, "Triggers"): the
//! `schedule_state` table, [`due`] (what each entry of each latest
//! version owes now) and [`mark`] (its `last_fire`, and the
//! `schedule_missed` row). fleetd looks each tick, marks each due entry,
//! then queues its run through the one trigger entry.
//!
//! - A fire within [`ON_TIME`] of now is on time and runs. Older fires were
//!   missed (fleetd down, the kill switch on): with `catch_up` one run for
//!   the last; else none, and one `schedule_missed {procedure, at, count}`.
//! - While the kill switch is on nothing is due: its fires are missed.
//! - A disabled procedure's fires pass: its `last_fire` moves on, with no
//!   run and no row, so enabling it starts no burst.
//! - A save that changes an entry sets its `last_fire` to the save's time:
//!   no burst. [`due`] finds the save from the versions, so the save
//!   itself writes nothing here.
//!
//! An entry is marked before its run is queued: a crash between the two
//! loses that fire rather than running it twice.

use std::time::Duration;

use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::store::transaction;
use super::{ProcedureError, Version, get, latest};
use crate::Timestamp;
use crate::fleet::supervision::kill_switch;
use crate::fleet::{Actor, FleetDb, FleetKind, Schema};
use crate::procedure::{Cron, Schedule};
use crate::timefmt::rfc3339;

type Result<T> = std::result::Result<T, ProcedureError>;

/// The schedule trigger's table. Never rename `procedure_schedules`.
pub const SCHEMA: Schema = Schema {
    feature: "procedure_schedules",
    migrations: &[
        // 1: the last fire handled per entry.
        "CREATE TABLE schedule_state (
           procedure TEXT    NOT NULL,
           idx       INTEGER NOT NULL,
           last_fire INTEGER NOT NULL,
           PRIMARY KEY (procedure, idx)
         );",
    ],
};

/// How late a fire may be and still run as on time: fleetd looks more
/// often than once a minute, so only a fleetd that was down (or the kill
/// switch) makes a fire older.
pub const ON_TIME: Duration = Duration::from_secs(90);

/// The most fires one look counts per entry: a minute cron's 34 days.
const MAX_FIRES: u32 = 50_000;

/// Kind `schedule_missed`: fires of an entry that ran no run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleMissed {
    pub procedure: String,
    /// The last missed fire.
    pub at: Timestamp,
    pub count: u32,
}

impl FleetKind for ScheduleMissed {
    const KIND: &'static str = "schedule_missed";
    const V: u32 = 1;
}

/// What one schedule entry owes now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    pub procedure: String,
    /// The entry of `meta.trigger.schedule`.
    pub idx: u32,
    pub entry: Schedule,
    /// The fire a run starts for: the on-time one, or with `catch_up` the
    /// last missed one.
    pub run: Option<Timestamp>,
    /// The missed fires that no run covers: the last one and their count.
    pub missed: Option<(Timestamp, u32)>,
    /// The entry's new `last_fire`.
    pub last: Timestamp,
}

/// The `input` of a scheduled run: `{trigger: {kind: "schedule", cron, at}}`,
/// `at` the fire time.
#[must_use]
pub fn schedule_input(entry: &Schedule, at: Timestamp) -> Value {
    json!({ "trigger": { "kind": "schedule", "cron": entry.cron, "at": rfc3339(at) } })
}

/// Each entry of each live procedure's latest version that owes a run, a
/// `schedule_missed` row or a new `last_fire` at `now`. Pure over the
/// versions and `schedule_state`; nothing while the kill switch is on.
///
/// # Errors
///
/// SQLite failures; a version that is not readable.
pub fn due(db: &Connection, now: Timestamp) -> Result<Vec<Due>> {
    if kill_switch(db)? {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare_cached(
        "SELECT name, enabled FROM procedures WHERE deleted_at IS NULL ORDER BY name",
    )?;
    let names = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for (name, enabled) in names {
        let latest = latest(db, &name)?;
        for (i, entry) in latest.meta.trigger.schedule.iter().enumerate() {
            let idx = u32::try_from(i).unwrap_or(u32::MAX);
            let state: Option<Timestamp> = db
                .query_row(
                    "SELECT last_fire FROM schedule_state WHERE procedure = ?1 AND idx = ?2",
                    params![name, idx],
                    |r| r.get(0).map(Timestamp),
                )
                .optional()?;
            let base = since(db, &latest, i, state)?;
            let look = Look { entry, base, state, now, enabled };
            if let Some((run, missed, last)) = look.owed() {
                let (procedure, entry) = (name.clone(), entry.clone());
                out.push(Due { procedure, idx, entry, run, missed, last });
            }
        }
    }
    Ok(out)
}

/// Records `due`: the entry's `last_fire`, and its `schedule_missed` row
/// by fleetd. The run, if any, is the caller's to queue next.
///
/// # Errors
///
/// SQLite failures.
pub fn mark(db: &mut FleetDb, due: &Due) -> Result<()> {
    transaction(db, |tx| {
        tx.db().execute(
            "INSERT INTO schedule_state (procedure, idx, last_fire) VALUES (?1, ?2, ?3)
             ON CONFLICT (procedure, idx) DO UPDATE SET last_fire = excluded.last_fire",
            params![due.procedure, due.idx, due.last.as_millis()],
        )?;
        if let Some((at, count)) = due.missed {
            let row = ScheduleMissed { procedure: due.procedure.clone(), at, count };
            tx.append(&Actor::Fleetd, None, &row)?;
        }
        Ok(())
    })
}

/// Since when entry `i` of `latest` has been as it is: `state` (its
/// `last_fire`) if the entry was the same in the version of that time,
/// else the time of the first save since that left it as it is now.
fn since(
    db: &Connection,
    latest: &Version,
    i: usize,
    state: Option<Timestamp>,
) -> Result<Timestamp> {
    let name = latest.head.procedure.as_str();
    let entry = latest.meta.trigger.schedule.get(i);
    let then: u64 = match state {
        Some(t) => db
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM procedure_versions
                  WHERE procedure = ?1 AND saved_at <= ?2",
                params![name, t.as_millis()],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| u64::try_from(v).unwrap_or(0))?,
        None => 0,
    };
    let mut since = latest.head.saved_at;
    let mut v = latest.head.version;
    while v > then + 1 {
        let prev = get(db, name, v - 1)?;
        if prev.meta.trigger.schedule.get(i) != entry {
            return Ok(since);
        }
        since = prev.head.saved_at;
        v -= 1;
    }
    match state {
        Some(t) if then >= latest.head.version => Ok(t),
        Some(t) if then > 0 && get(db, name, then)?.meta.trigger.schedule.get(i) == entry => Ok(t),
        _ => Ok(since),
    }
}

/// One entry's fires since `base`.
struct Look<'a> {
    entry: &'a Schedule,
    base: Timestamp,
    state: Option<Timestamp>,
    now: Timestamp,
    enabled: bool,
}

type Owed = (Option<Timestamp>, Option<(Timestamp, u32)>, Timestamp);

impl Look<'_> {
    /// The run, the missed row and the new `last_fire`; `None` when
    /// nothing changes.
    fn owed(&self) -> Option<Owed> {
        let cron = Cron::parse(&self.entry.cron).ok()?;
        let zone = TimeZone::get(&self.entry.tz).ok()?;
        let late = Timestamp(self.now.as_millis() - i64::try_from(ON_TIME.as_millis()).ok()?);
        let (mut on_time, mut missed, mut count, mut last) = (None, None, 0u32, self.base);
        for _ in 0..MAX_FIRES {
            match cron.next(&zone, last) {
                Some(f) if f <= self.now => {
                    if f > late {
                        on_time = Some(f);
                    } else {
                        (missed, count) = (Some(f), count + 1);
                    }
                    last = f;
                }
                _ => break,
            }
        }
        if on_time.is_none() && missed.is_none() && self.state == Some(last) {
            return None;
        }
        if !self.enabled {
            return Some((None, None, last));
        }
        Some(match (on_time, missed) {
            (on_time, Some(m)) if self.entry.catch_up => (Some(on_time.unwrap_or(m)), None, last),
            (on_time, missed) => (on_time, missed.map(|m| (m, count)), last),
        })
    }
}

#[cfg(test)]
#[path = "schedule_tests.rs"]
mod tests;
