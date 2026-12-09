//! Alerts to the operator (`fleetd/supervision.md`, "Alerts to the
//! operator"). Every source writes one `alert` row ([`raise`], or a
//! replica's `alert_raised` through [`scan`]); one pusher walks the rows
//! in seq order ([`next`], [`done`]).
//!
//! - A replica alert is copied once: its row holds the agent seq, and
//!   [`scan`] starts after the highest one, so a fleetd restart copies
//!   nothing again (invariant 3).
//! - The push cursor is in `alert_cursor`, so a restart pushes nothing again.
//! - The pusher walks a procedure run's operator push (a `proc_push` row,
//!   `fleet::procedures::notify::ProcPush`) with the alert rows, in the
//!   same order and with the same retries; its `alert_quiet` key is
//!   `proc:<name>` and the run's status (daffy-c785a4).
//! - Each row's [`Delivery`] is in `alert_deliveries`: [`failed`] records a
//!   push that did not arrive (the row stays first in line), [`done`] one
//!   that did or was coalesced; [`deliveries`] reads them.
//! - An alert with the agent and code of one pushed within
//!   `supervision.alert_quiet` is recorded but not pushed: a replica
//!   alert, which is an event of the agent's log.
//! - fleetd's own alert ([`raise_quiet`]) writes no row for a repeat
//!   within `alert_quiet`: its source sees the same condition at each look,
//!   or an outside caller can send it, and a row each time would grow
//!   `fleet.db` without bound.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;

use super::super::procedures::notify::{PROC_FAILED, ProcPush};
use super::super::{Actor, AgentName, Alert, FleetDb, FleetError, FleetKind, Result};
use crate::{Seq, Timestamp};

/// One `alert` row the pusher has not handled yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    pub seq: Seq,
    pub ts: Timestamp,
    /// The agent, or `proc:<name>` for a run's push: with `code`, the key
    /// of `alert_quiet`.
    pub agent: Option<String>,
    /// The alert code, or a run's status.
    pub code: String,
    pub text: String,
    /// A run's push title, in place of [`Due::title`]'s.
    pub heading: Option<String>,
    /// `false`: the same agent and code was pushed within `alert_quiet`.
    pub push: bool,
}

/// The longest push body, in bytes. notify answers 400 "body exceeds
/// maximum length" somewhere between 1962 bytes (pushed) and 4324 (refused),
/// seen live 2026-11-07; the full text stays in the row.
pub const BODY_MAX: usize = 1800;

/// What a clipped body ends with.
const CUT: &str = "… (cut: daffy fleet alerts)";

impl Due {
    /// The push's title: `daffy <agent or fleet>: <code>`.
    #[must_use]
    pub fn title(&self) -> String {
        if let Some(h) = &self.heading {
            return h.clone();
        }
        format!("daffy {}: {}", self.agent.as_deref().unwrap_or("fleet"), self.code)
    }

    /// The push's body: `text`, cut to at most [`BODY_MAX`] bytes, so
    /// notify never refuses a row for its length.
    #[must_use]
    pub fn body(&self) -> String {
        if self.text.len() <= BODY_MAX {
            return self.text.clone();
        }
        format!("{}{CUT}", clip(&self.text, BODY_MAX - CUT.len()))
    }
}

/// Appends fleetd's own alert `code` about `agent` (or the fleet).
///
/// # Errors
///
/// SQLite failures.
pub fn raise(db: &mut FleetDb, agent: Option<&str>, code: &str, text: &str) -> Result<Seq> {
    let alert = Alert { code: code.into(), text: text.into(), seq: None };
    db.append(&Actor::Fleetd, agent, &alert)
}

/// As [`raise`], unless an `alert` row with this agent (or the fleet) and
/// code is newer than `quiet`: for a source that would raise on every
/// look. `None` when nothing was written.
///
/// # Errors
///
/// SQLite failures.
pub fn raise_quiet(
    db: &mut FleetDb,
    agent: Option<&str>,
    code: &str,
    text: &str,
    quiet: Duration,
) -> Result<Option<Seq>> {
    let since = db.clock().now().as_millis() - ms(quiet);
    let recent: Option<i64> = db
        .db()
        .query_row(
            "SELECT 1 FROM fleet_events WHERE kind = 'alert' AND agent IS ?1
             AND json_extract(payload, '$.code') = ?2 AND ts > ?3 LIMIT 1",
            params![agent, code, since],
            |r| r.get(0),
        )
        .optional()?;
    if recent.is_some() {
        return Ok(None);
    }
    raise(db, agent, code, text).map(Some)
}

fn ms(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

/// Copies each `alert_raised` of `agent`'s replica at `replica` that has
/// no `alert` row yet into one, in seq order. Returns how many.
///
/// # Errors
///
/// SQLite failures of either DB.
pub fn scan(db: &mut FleetDb, agent: &AgentName, replica: &Path) -> Result<usize> {
    if !replica.exists() {
        return Ok(0);
    }
    let after: i64 = db.db().query_row(
        "SELECT COALESCE(MAX(json_extract(payload, '$.seq')), 0) FROM fleet_events
         WHERE kind = 'alert' AND agent = ?1",
        [agent.as_str()],
        |r| r.get(0),
    )?;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(replica, flags)?;
    let raised: Vec<(i64, String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT seq, json_extract(payload, '$.code'), json_extract(payload, '$.text')
             FROM events WHERE kind = 'alert_raised' AND seq > ?1
             AND seq <= (SELECT replicated_seq FROM replica) ORDER BY seq",
        )?;
        let rows = stmt.query_map([after], |r| {
            Ok((r.get(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?))
        })?;
        rows.map(|r| r.map(|(s, c, t)| (s, c.unwrap_or_default(), t.unwrap_or_default())))
            .collect::<rusqlite::Result<_>>()?
    };
    if raised.is_empty() {
        return Ok(0);
    }
    let actor = Actor::Agent(agent.clone());
    db.transaction(|tx| {
        for (seq, code, text) in &raised {
            let seq = Some(Seq(u64::try_from(*seq).unwrap_or(0)));
            let alert = Alert { code: code.clone(), text: text.clone(), seq };
            tx.append(&actor, Some(agent.as_str()), &alert)?;
        }
        Ok(raised.len())
    })
}

/// The first `alert` or `proc_push` row after the push cursor, with
/// whether to push it.
///
/// # Errors
///
/// SQLite failures; a row that does not decode.
pub fn next(db: &Connection, quiet: Duration) -> Result<Option<Due>> {
    let row: Option<(i64, i64, String, Option<String>, String)> = db
        .query_row(
            "SELECT seq, ts, kind, agent, payload FROM fleet_events
             WHERE kind IN ('alert', 'proc_push') AND seq > (SELECT seq FROM alert_cursor)
             ORDER BY seq LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((seq, ts, kind, agent, payload)) = row else { return Ok(None) };
    let bad = |e: serde_json::Error| FleetError::Storage {
        detail: format!("fleet event {seq}: {kind}: {e}"),
    };
    let mut due = Due {
        seq: Seq(u64::try_from(seq).unwrap_or(0)),
        ts: Timestamp(ts),
        agent,
        code: String::new(),
        text: String::new(),
        heading: None,
        push: true,
    };
    if kind == ProcPush::KIND {
        let p: ProcPush = serde_json::from_str(&payload).map_err(bad)?;
        due.agent = Some(format!("proc:{}", p.procedure));
        (due.code, due.text, due.heading) = (p.status, p.body, Some(p.title));
    } else {
        let alert: Alert = serde_json::from_str(&payload).map_err(bad)?;
        // A procedure's failure goes to the operator per its `notify.failed`
        // (a `proc_push` row), not as an alert's push.
        due.push = alert.code != PROC_FAILED;
        (due.code, due.text) = (alert.code, alert.text);
    }
    let pushed: Option<i64> = db
        .query_row(
            "SELECT ts FROM alert_pushes WHERE agent = ?1 AND code = ?2",
            params![due.agent.as_deref().unwrap_or_default(), due.code],
            |r| r.get(0),
        )
        .optional()?;
    due.push &= pushed.is_none_or(|at| ts - at >= ms(quiet));
    Ok(Some(due))
}

/// `due` is handled: pushed (`due.push`) or coalesced. Moves the cursor
/// past it, records its delivery, and for a push records its time for
/// `alert_quiet`.
///
/// # Errors
///
/// SQLite failures.
pub fn done(db: &mut FleetDb, due: &Due) -> Result<()> {
    db.transaction(|tx| {
        let seq = i64::try_from(due.seq.get()).unwrap_or(i64::MAX);
        tx.db().execute("UPDATE alert_cursor SET seq = ?1", [seq])?;
        let (state, tries) = if due.push { (State::Pushed, 1) } else { (State::Quiet, 0) };
        tx.db().execute(
            "INSERT INTO alert_deliveries (seq, state, at, tries, error)
             VALUES (?1, ?2, ?3, ?4, NULL)
             ON CONFLICT(seq) DO UPDATE SET state = excluded.state, at = excluded.at,
               tries = tries + excluded.tries, error = NULL",
            params![seq, state.as_str(), tx.now().as_millis(), tries],
        )?;
        if due.push {
            tx.db().execute(
                "INSERT INTO alert_pushes (agent, code, ts) VALUES (?1, ?2, ?3)
                 ON CONFLICT(agent, code) DO UPDATE SET ts = excluded.ts",
                params![due.agent.as_deref().unwrap_or_default(), due.code, due.ts.as_millis()],
            )?;
        }
        Ok(())
    })
}

/// The longest `error` [`failed`] keeps, in bytes.
const ERROR_MAX: usize = 500;

/// A push of `due` did not arrive: records `error` and one more try. The
/// cursor stays, so `due` is first in line again.
///
/// # Errors
///
/// SQLite failures.
pub fn failed(db: &mut FleetDb, due: &Due, error: &str) -> Result<()> {
    let error = clip(error.trim(), ERROR_MAX);
    db.transaction(|tx| {
        let seq = i64::try_from(due.seq.get()).unwrap_or(i64::MAX);
        tx.db().execute(
            "INSERT INTO alert_deliveries (seq, state, at, tries, error)
             VALUES (?1, ?2, ?3, 1, ?4)
             ON CONFLICT(seq) DO UPDATE SET state = excluded.state, at = excluded.at,
               tries = tries + 1, error = excluded.error",
            params![seq, State::Failed.as_str(), tx.now().as_millis(), error],
        )?;
        Ok(())
    })
}

/// notify refused `due` for good (a 4xx that is no timeout or rate limit):
/// records `error` and one more try, and moves the cursor past it, so the
/// rows after it are pushed.
///
/// # Errors
///
/// SQLite failures.
pub fn rejected(db: &mut FleetDb, due: &Due, error: &str) -> Result<()> {
    let error = clip(error.trim(), ERROR_MAX);
    db.transaction(|tx| {
        let seq = i64::try_from(due.seq.get()).unwrap_or(i64::MAX);
        tx.db().execute("UPDATE alert_cursor SET seq = ?1", [seq])?;
        tx.db().execute(
            "INSERT INTO alert_deliveries (seq, state, at, tries, error)
             VALUES (?1, ?2, ?3, 1, ?4)
             ON CONFLICT(seq) DO UPDATE SET state = excluded.state, at = excluded.at,
               tries = tries + 1, error = excluded.error",
            params![seq, State::Rejected.as_str(), tx.now().as_millis(), error],
        )?;
        Ok(())
    })
}

fn clip(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let end = (0..=max).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0);
    &s[..end]
}

/// Where an alert row's push stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Not tried yet.
    Pending,
    /// The last try did not arrive; the pusher tries again with backoff.
    Failed,
    /// notify refused it for good; the pusher moved on.
    Rejected,
    /// notify took it.
    Pushed,
    /// Coalesced by `supervision.alert_quiet`: not pushed, on purpose.
    Quiet,
    /// Handled before fleetd recorded deliveries: pushed or coalesced.
    Done,
}

impl State {
    /// The name in `alert_deliveries` and in `daffy fleet alerts`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Failed => "failed",
            Self::Rejected => "rejected",
            Self::Pushed => "pushed",
            Self::Quiet => "quiet",
            Self::Done => "done",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "failed" => Self::Failed,
            "rejected" => Self::Rejected,
            "pushed" => Self::Pushed,
            "quiet" => Self::Quiet,
            "done" => Self::Done,
            _ => Self::Pending,
        }
    }
}

/// One alert row's delivery to notify.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Delivery {
    pub state: State,
    /// When it was pushed or coalesced, or the last failed try.
    pub at: Option<Timestamp>,
    /// Pushes tried, failed ones included.
    pub tries: u32,
    /// Why the last try failed; only while `state` is `failed` or `rejected`.
    pub error: Option<String>,
}

impl Delivery {
    /// A row the pusher has not tried.
    pub const PENDING: Self = Self { state: State::Pending, at: None, tries: 0, error: None };
}

/// The delivery of each alert row from `from` on that has one; a row
/// with none is [`Delivery::PENDING`].
///
/// # Errors
///
/// SQLite failures.
pub fn deliveries(db: &Connection, from: Seq) -> Result<BTreeMap<Seq, Delivery>> {
    let mut stmt = db.prepare_cached(
        "SELECT seq, state, at, tries, error FROM alert_deliveries WHERE seq >= ?1 ORDER BY seq",
    )?;
    let from = i64::try_from(from.get()).unwrap_or(i64::MAX);
    let rows = stmt.query_map([from], |r| {
        let seq: i64 = r.get(0)?;
        let state: String = r.get(1)?;
        let delivery = Delivery {
            state: State::parse(&state),
            at: Some(Timestamp(r.get(2)?)),
            tries: r.get(3)?,
            error: r.get(4)?,
        };
        Ok((Seq(u64::try_from(seq).unwrap_or(0)), delivery))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
