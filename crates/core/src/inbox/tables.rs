//! The `inbox` and `timers` projection tables (`core/inbox.md`, "Projection
//! tables") and the reads on them.

use rusqlite::{Connection, OptionalExtension, params};

use std::time::Duration;

use crate::log::payloads::WakeVerdict;
use crate::log::{Event, EventKind, Projection, Source, Store};
use crate::{Seq, Timestamp};

fn int(seq: Seq) -> i64 {
    i64::try_from(seq.get()).unwrap_or(i64::MAX)
}

fn seq(n: i64) -> Seq {
    Seq(u64::try_from(n).unwrap_or(0))
}

/// The `inbox` table: one row per item, its status and its envelope.
pub(crate) struct InboxTable;

impl Projection for InboxTable {
    fn name(&self) -> &'static str {
        "inbox"
    }

    fn version(&self) -> u32 {
        2
    }

    fn tables(&self) -> &'static [&'static str] {
        &["inbox"]
    }

    fn schema(&self) -> &'static str {
        "CREATE TABLE inbox (
           item_seq      INTEGER PRIMARY KEY REFERENCES events(seq),
           status        TEXT NOT NULL CHECK (status IN ('pending','deferred','delivered','dropped')),
           source        TEXT NOT NULL,
           dedupe_key    TEXT NOT NULL,
           delivered_seq INTEGER REFERENCES events(seq),
           ambient       INTEGER NOT NULL,
           received      INTEGER NOT NULL,
           UNIQUE (source, dedupe_key)
         );
         CREATE INDEX inbox_status ON inbox(status, item_seq);"
    }

    fn apply(&self, db: &Connection, event: &Event) -> crate::log::Result<()> {
        match &event.kind {
            EventKind::InboxReceived(item) => {
                // receive never logs a duplicate (invariant 2); ignoring one
                // keeps the table a function of any log.
                db.execute(
                    "INSERT OR IGNORE INTO inbox (item_seq, status, source, dedupe_key, ambient, received) VALUES (?1, 'pending', ?2, ?3, ?4, ?5)",
                    params![
                        int(event.seq),
                        item.source.as_str(),
                        item.dedupe_key,
                        item.ambient,
                        event.ts.as_millis()
                    ],
                )?;
            }
            EventKind::WakeDecided(w) => {
                let status = match w.verdict {
                    WakeVerdict::Wake => "pending",
                    WakeVerdict::Defer => "deferred",
                    WakeVerdict::Drop => "dropped",
                };
                db.execute(
                    "UPDATE inbox SET status = ?1 WHERE item_seq = ?2 AND status != 'delivered'",
                    params![status, int(w.item)],
                )?;
            }
            EventKind::InboxDelivered(d) => {
                for item in &d.items {
                    db.execute(
                        "UPDATE inbox SET status = 'delivered', delivered_seq = ?1 WHERE item_seq = ?2",
                        params![int(event.seq), int(*item)],
                    )?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// The `timers` table: one row per `timer_set`, with the next `fire_at`.
pub(crate) struct TimersTable;

impl Projection for TimersTable {
    fn name(&self) -> &'static str {
        "timers"
    }

    fn version(&self) -> u32 {
        1
    }

    fn tables(&self) -> &'static [&'static str] {
        &["timers"]
    }

    fn schema(&self) -> &'static str {
        "CREATE TABLE timers (
           timer_seq INTEGER PRIMARY KEY REFERENCES events(seq),
           step_id   INTEGER NOT NULL REFERENCES events(seq),
           fire_at   INTEGER NOT NULL,
           repeat    TEXT,
           reason    TEXT NOT NULL,
           status    TEXT NOT NULL CHECK (status IN ('pending','fired','cancelled')),
           UNIQUE (step_id)
         );"
    }

    fn apply(&self, db: &Connection, event: &Event) -> crate::log::Result<()> {
        match &event.kind {
            EventKind::TimerSet(t) => {
                // set_timer always links a step; a timer_set with none has no row.
                let Some(step_id) = event.step_id else { return Ok(()) };
                db.execute(
                    "INSERT OR IGNORE INTO timers (timer_seq, step_id, fire_at, repeat, reason, status)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'pending')",
                    params![
                        int(event.seq),
                        int(step_id),
                        t.fire_at.as_millis(),
                        t.repeat,
                        t.reason
                    ],
                )?;
            }
            EventKind::TimerCancelled(c) => {
                db.execute(
                    "UPDATE timers SET status = 'cancelled' WHERE timer_seq = ?1 AND status = 'pending'",
                    [int(c.timer)],
                )?;
            }
            EventKind::InboxReceived(item) if item.source.family() == "timer" => {
                let Some(timer) = item.meta.get("timer").and_then(serde_json::Value::as_i64) else {
                    return Ok(());
                };
                match item.meta.get("next_fire_at").and_then(serde_json::Value::as_i64) {
                    Some(next) => db.execute(
                        "UPDATE timers SET fire_at = ?1 WHERE timer_seq = ?2 AND status = 'pending'",
                        params![next, timer],
                    )?,
                    None => db.execute(
                        "UPDATE timers SET status = 'fired' WHERE timer_seq = ?1 AND status = 'pending'",
                        [timer],
                    )?,
                };
            }
            _ => {}
        }
        Ok(())
    }
}

/// The seq of the item with this `(source, dedupe_key)`, if any.
///
/// # Errors
///
/// SQLite failures.
pub fn find(db: &Connection, source: &Source, key: &str) -> crate::log::Result<Option<Seq>> {
    let found: Option<i64> = db
        .query_row(
            "SELECT item_seq FROM inbox WHERE source = ?1 AND dedupe_key = ?2",
            params![source.as_str(), key],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.map(seq))
}

/// Items with status `pending` or `deferred`, in seq order.
///
/// # Errors
///
/// SQLite failures.
pub fn pending(store: &Store) -> crate::log::Result<Vec<Seq>> {
    let mut stmt = store.db().prepare_cached(
        "SELECT item_seq FROM inbox WHERE status IN ('pending','deferred') ORDER BY item_seq",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
    Ok(rows.map(|r| r.map(seq)).collect::<rusqlite::Result<_>>()?)
}

/// True if any item has status `pending`, or the ambient wake is due at
/// `now`: the agent wakes. `ambient` is `channels.ambient_wake`.
///
/// # Errors
///
/// SQLite failures.
pub fn should_wake(
    store: &Store,
    ambient: Option<Duration>,
    now: Timestamp,
) -> crate::log::Result<bool> {
    let n: i64 = store.db().query_row(
        "SELECT EXISTS (SELECT 1 FROM inbox WHERE status = 'pending')",
        [],
        |r| r.get(0),
    )?;
    Ok(n != 0 || ambient_wake(store, ambient)?.is_some_and(|at| at <= now))
}

/// When the deferred ambient items wake the agent: `ambient` after the
/// newest one ("Ambient items"). `None` with no such item, or when
/// `ambient` is `None` (`off`).
///
/// # Errors
///
/// SQLite failures.
pub fn ambient_wake(
    store: &Store,
    ambient: Option<Duration>,
) -> crate::log::Result<Option<Timestamp>> {
    let Some(after) = ambient else { return Ok(None) };
    let newest: Option<i64> = store.db().query_row(
        "SELECT MAX(received) FROM inbox WHERE status = 'deferred' AND ambient = 1",
        [],
        |r| r.get(0),
    )?;
    let after = i64::try_from(after.as_millis()).unwrap_or(i64::MAX);
    Ok(newest.map(|t| Timestamp(t.saturating_add(after))))
}

/// A timer's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerStatus {
    Pending,
    Fired,
    Cancelled,
}

impl TimerStatus {
    /// The word in the table and in tool outputs.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Fired => "fired",
            Self::Cancelled => "cancelled",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "fired" => Self::Fired,
            "cancelled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }
}

/// One row of the `timers` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timer {
    /// The `timer_set` event: the timer's id.
    pub seq: Seq,
    /// The step that set it.
    pub step_id: Seq,
    /// The next fire time.
    pub fire_at: Timestamp,
    pub repeat: Option<String>,
    pub reason: String,
    pub status: TimerStatus,
}

const TIMER: &str = "SELECT timer_seq, step_id, fire_at, repeat, reason, status FROM timers";

fn timer_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Timer> {
    Ok(Timer {
        seq: seq(r.get(0)?),
        step_id: seq(r.get(1)?),
        fire_at: Timestamp(r.get(2)?),
        repeat: r.get(3)?,
        reason: r.get(4)?,
        status: TimerStatus::parse(&r.get::<_, String>(5)?),
    })
}

/// Every pending timer, earliest `fire_at` first.
///
/// # Errors
///
/// SQLite failures.
pub fn timers(store: &Store) -> crate::log::Result<Vec<Timer>> {
    pending_timers(store.db())
}

pub(super) fn pending_timers(db: &Connection) -> crate::log::Result<Vec<Timer>> {
    let mut stmt = db
        .prepare_cached(&format!("{TIMER} WHERE status = 'pending' ORDER BY fire_at, timer_seq"))?;
    Ok(stmt.query_map([], timer_row)?.collect::<rusqlite::Result<_>>()?)
}

/// The timer with id `timer`, in any status.
pub(super) fn timer(db: &Connection, timer: Seq) -> crate::log::Result<Option<Timer>> {
    Ok(db
        .query_row(&format!("{TIMER} WHERE timer_seq = ?1"), [int(timer)], timer_row)
        .optional()?)
}

/// The timer that the step `step_id` set, if any.
pub(super) fn timer_of_step(db: &Connection, step_id: Seq) -> crate::log::Result<Option<Seq>> {
    let found: Option<i64> = db
        .query_row("SELECT timer_seq FROM timers WHERE step_id = ?1", [int(step_id)], |r| r.get(0))
        .optional()?;
    Ok(found.map(seq))
}
