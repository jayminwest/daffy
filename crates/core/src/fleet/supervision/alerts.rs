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
//! - A descendant's `budget` or `fleet_budget` alert folds into an
//!   ancestor's open or recent alert of the same code: recorded, not
//!   pushed, so one cap is one push (daffy-aaf7d5, [`super::folding`]).
//! - fleetd's own alert ([`raise_quiet`]) writes no row for a repeat
//!   within `alert_quiet`: its source sees the same condition at each look,
//!   or an outside caller can send it, and a row each time would grow
//!   `fleet.db` without bound.
//! - A row the operator acked (`alert_acks`) is recorded but never pushed:
//!   the cursor moves past it (daffy-fd3dbb).
//! - One row older than [`STALE`] is late, and more than one row due at a
//!   look is a backlog: [`batch`] drains either as one summary push
//!   (`daffy fleet: backlog`), so a fleetd that was not pushing does not
//!   burst ([`SUMMARY_MAX`] rows a summary, daffy-fd3dbb).
//! - [`cursor`] is the push cursor and its lag: the rows past it that the
//!   pusher has not handled, for `daffy fleet status` (daffy-21a89e).
//! - While a fleet outage alert is open ([`OUTAGE`], [`FLEET_SILENT`]), an
//!   agent's [`FOLDED`] code is recorded but not pushed: one outage is one
//!   push, and `agent_down`'s `ssh … systemctl status agentd` is the wrong
//!   step then (daffy-3666cd).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;

use super::super::procedures::notify::{PROC_FAILED, ProcPush};
use super::super::{Actor, AgentName, Alert, FleetDb, FleetError, FleetKind, Result};
use super::acks;
use crate::units::format_duration;
use crate::{Seq, Timestamp};

/// The stale bound: a row older than this when the pusher looks is late
/// (`fleetd/supervision.md`, "Alerts to the operator"): it goes out in a
/// backlog summary, never as a live push (daffy-fd3dbb).
pub const STALE: Duration = Duration::from_mins(15);

/// The most rows one backlog summary drains. A longer backlog takes one
/// summary per this many rows, so a summary stays short.
pub const SUMMARY_MAX: usize = 200;

/// The code of a backlog summary's push: `daffy fleet: backlog`.
pub const BACKLOG: &str = "backlog";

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

/// The most agent-and-code groups one summary names; the rest are counted.
const NAMED_MAX: usize = 12;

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
    /// `false`: the same agent and code was pushed within `alert_quiet`,
    /// the row is acked, it is a procedure's failure, or an open fleet
    /// outage alert folds it under itself (daffy-3666cd).
    pub push: bool,
    /// The operator acked the row (`alert_acks`) before the pusher got to
    /// it: never pushed (daffy-fd3dbb).
    pub acked: bool,
    /// Older than [`STALE`] when the pusher looked: late, so it goes out in
    /// a backlog summary (daffy-fd3dbb).
    pub late: bool,
}

/// One push the pusher makes: one live row, or the backlog it drains as one
/// summary (daffy-fd3dbb). The cursor moves past every row it covers,
/// pushed, acked or quiet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    /// What goes to notify: the row itself, or the summary; `None` when
    /// every row it covers is acked or quiet, so nothing is pushed.
    pub push: Option<Due>,
    /// Every row the push covers, in seq order; the cursor moves past the
    /// last.
    pub rows: Vec<Due>,
    /// `push` is a summary of `rows`, not one of them.
    pub summary: bool,
}

impl Batch {
    /// The row whose delivery records a failed push: the first one that
    /// would have been pushed.
    #[must_use]
    pub fn first(&self) -> Option<&Due> {
        self.rows.iter().find(|d| d.push)
    }
}

/// The longest push body, in bytes. notify answers 400 "body exceeds
/// maximum length" somewhere between 1962 bytes (pushed) and 4324 (refused),
/// seen live 2026-11-07; the full text stays in the row.
pub const BODY_MAX: usize = 1800;

/// The most bytes of an agent and of a code a cut body names: both are
/// short, and the suffix must leave most of [`BODY_MAX`] for the text.
const NAME_MAX: usize = 40;

impl Due {
    /// The push's title: `daffy <agent or fleet>: <code>`.
    #[must_use]
    pub fn title(&self) -> String {
        if let Some(h) = &self.heading {
            return h.clone();
        }
        format!("daffy {}: {}", self.agent.as_deref().unwrap_or("fleet"), self.code)
    }

    /// The push's body: `text`, cut to at most [`BODY_MAX`] bytes at a char
    /// boundary, so notify never refuses a row for its length. The cut ends
    /// with a suffix naming the row, so the whole text is one `daffy fleet
    /// alerts` away (daffy-b1f115).
    #[must_use]
    pub fn body(&self) -> String {
        if self.text.len() <= BODY_MAX {
            return self.text.clone();
        }
        let cut = self.cut();
        format!("{}{cut}", clip(&self.text, BODY_MAX - cut.len()))
    }

    /// What a cut body ends with: `\n… (alert 768 pm paused cut: daffy fleet
    /// alerts)`. The seq, agent and code survive the cut; both names are
    /// clipped, so the suffix stays far under [`BODY_MAX`].
    fn cut(&self) -> String {
        let agent = clip(self.agent.as_deref().unwrap_or("fleet"), NAME_MAX);
        let code = clip(self.code.as_str(), NAME_MAX);
        format!("\n… (alert {} {agent} {code} cut: daffy fleet alerts)", self.seq.get())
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
/// whether to push it, whether the operator acked it and whether it is
/// stale.
///
/// # Errors
///
/// SQLite failures; a row that does not decode.
pub fn next(db: &Connection, quiet: Duration, now: Timestamp) -> Result<Option<Due>> {
    row_after(db, cursor_seq(db)?, quiet, now)
}

/// The next push the pusher makes: the first row after the cursor when it
/// is fresh and alone, or one summary of the backlog it drains
/// (`fleetd/supervision.md`, "Alerts to the operator"; daffy-fd3dbb).
/// `None` when no row is left.
///
/// # Errors
///
/// SQLite failures; a row that does not decode.
pub fn batch(db: &Connection, quiet: Duration, now: Timestamp) -> Result<Option<Batch>> {
    let mut after = cursor_seq(db)?;
    let mut rows: Vec<Due> = Vec::new();
    // Rows of one batch are not quieted against each other: the batch is one
    // push, and a summary names a repeated code with its count. `alert_quiet`
    // reads the pushes recorded before this look, and [`done_batch`] records
    // this batch's for the next one.
    while rows.len() < SUMMARY_MAX {
        let Some(due) = row_after(db, after, quiet, now)? else { break };
        after = i64::try_from(due.seq.get()).unwrap_or(i64::MAX);
        rows.push(due);
    }
    if rows.is_empty() {
        return Ok(None);
    }
    let summary = is_summary(&mut rows, quiet);
    let pushing: Vec<Due> = rows.iter().filter(|d| d.push).cloned().collect();
    let push = if summary {
        let seq = rows.last().map_or(Seq(0), |d| d.seq);
        Some(Due {
            seq,
            ts: now,
            agent: None,
            code: BACKLOG.into(),
            text: summary_text(&pushing, now),
            heading: None,
            push: true,
            acked: false,
            late: false,
        })
    } else {
        pushing.into_iter().next()
    };
    Ok(Some(Batch { push, rows, summary }))
}

/// Whether `rows` needs a backlog summary; if not, fresh same-`(agent, code)`
/// rows within `quiet` of the first one are quieted (`push = false`) so the
/// first goes out live and repeats record `quiet`.
fn is_summary(rows: &mut [Due], quiet: Duration) -> bool {
    let mut first: Option<(&str, &str, i64)> = None;
    let mut repeats = Vec::new();
    let limit = ms(quiet);
    for (idx, due) in rows.iter().enumerate() {
        if !due.push {
            continue;
        }
        if due.late {
            return true;
        }
        let agent = due.agent.as_deref().unwrap_or_default();
        let ts = due.ts.as_millis();
        match first {
            Some((a, c, at)) if a == agent && c == due.code && ts - at < limit => {
                repeats.push(idx);
            }
            Some(_) => return true,
            None => first = Some((agent, &due.code, ts)),
        }
    }
    for idx in repeats {
        rows[idx].push = false;
    }
    false
}

/// The first `alert` or `proc_push` row with `seq > after`, with whether to
/// push it, whether the operator acked it and whether it is stale.
fn row_after(db: &Connection, after: i64, quiet: Duration, now: Timestamp) -> Result<Option<Due>> {
    let row: Option<(i64, i64, String, Option<String>, String, i64)> = db
        .query_row(
            "SELECT e.seq, e.ts, e.kind, e.agent, e.payload,
                    EXISTS (SELECT 1 FROM alert_acks a WHERE a.alert_seq = e.seq)
             FROM fleet_events e
             WHERE e.kind IN ('alert', 'proc_push') AND e.seq > ?1
             ORDER BY e.seq LIMIT 1",
            [after],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let Some((seq, ts, kind, agent, payload, acked)) = row else { return Ok(None) };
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
        acked: acked != 0,
        late: now.saturating_since(Timestamp(ts)) > STALE,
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
        // A descendant's budget alert folds into an ancestor's open or
        // recent one: one cap, one push (daffy-aaf7d5).
        if due.push
            && let Some(agent) = due.agent.as_deref()
            && super::folding::folded(db, agent, &due.code, quiet, now)?
        {
            due.push = false;
        }
    }
    // An acked row is never pushed; the cursor still moves past it.
    due.push &= !due.acked;
    let pushed: Option<i64> = db
        .query_row(
            "SELECT ts FROM alert_pushes WHERE agent = ?1 AND code = ?2",
            params![due.agent.as_deref().unwrap_or_default(), due.code],
            |r| r.get(0),
        )
        .optional()?;
    due.push &= pushed.is_none_or(|at| ts - at >= ms(quiet));
    // One outage, one push: an open fleet outage alert covers its agents'
    // own `agent_down` and the like, whose `ssh … systemctl status agentd`
    // is the wrong step then. The rows stay open in `daffy fleet alerts`
    // and the dashboard, folded under the fleet alert (daffy-3666cd).
    if due.push && due.agent.is_some() && FOLDED.contains(&due.code.as_str()) {
        due.push = !acks::outage_open(db)?;
    }
    Ok(Some(due))
}

/// The seq of the last row the pusher handled (`alert_cursor`).
fn cursor_seq(db: &Connection) -> Result<i64> {
    Ok(db.query_row("SELECT seq FROM alert_cursor", [], |r| r.get(0))?)
}

/// The text of a backlog summary: how many rows, how old the oldest one is,
/// and each agent and code with its count, oldest first (daffy-fd3dbb).
fn summary_text(rows: &[Due], now: Timestamp) -> String {
    let oldest = rows.iter().map(|d| d.ts).min().unwrap_or(now);
    let age = format_duration(now.saturating_since(oldest));
    let mut groups: Vec<(String, u32)> = Vec::new();
    for due in rows {
        let name = format!("{} {}", due.agent.as_deref().unwrap_or("fleet"), due.code);
        match groups.iter_mut().find(|(n, _)| *n == name) {
            Some((_, count)) => *count += 1,
            None => groups.push((name, 1)),
        }
    }
    let more = groups.len().saturating_sub(NAMED_MAX);
    let parts: Vec<String> = groups
        .iter()
        .take(NAMED_MAX)
        .map(|(name, count)| if *count > 1 { format!("{name} x{count}") } else { name.clone() })
        .collect();
    let names = parts.join(", ");
    let names = if more > 0 { format!("{names} and {more} more") } else { names };
    let (what, them) = if rows.len() == 1 { ("alert", "it") } else { ("alerts", "them") };
    format!(
        "{} {what} while fleetd was not pushing (oldest {age} ago): {names}. \
         Read {them} with daffy fleet alerts.",
        rows.len()
    )
}

/// `batch` is handled: records each row's delivery, moves the cursor past
/// the last, and for each push records its time for `alert_quiet`.
///
/// # Errors
///
/// SQLite failures.
pub fn done_batch(db: &mut FleetDb, batch: &Batch) -> Result<()> {
    db.transaction(|tx| {
        let at = tx.now().as_millis();
        for due in &batch.rows {
            let seq = i64::try_from(due.seq.get()).unwrap_or(i64::MAX);
            let state = state_of(batch.summary, due);
            let tries = i64::from(matches!(state, State::Pushed | State::Late));
            tx.db().execute(
                "INSERT INTO alert_deliveries (seq, state, at, tries, error)
                 VALUES (?1, ?2, ?3, ?4, NULL)
                 ON CONFLICT(seq) DO UPDATE SET state = excluded.state, at = excluded.at,
                   tries = tries + excluded.tries, error = NULL",
                params![seq, state.as_str(), at, tries],
            )?;
            if due.push {
                tx.db().execute(
                    "INSERT INTO alert_pushes (agent, code, ts) VALUES (?1, ?2, ?3)
                     ON CONFLICT(agent, code) DO UPDATE SET ts = excluded.ts",
                    params![due.agent.as_deref().unwrap_or_default(), due.code, due.ts.as_millis()],
                )?;
            }
        }
        if let Some(last) = batch.rows.last() {
            let seq = i64::try_from(last.seq.get()).unwrap_or(i64::MAX);
            tx.db().execute("UPDATE alert_cursor SET seq = ?1", [seq])?;
        }
        Ok(())
    })
}

/// Where a row's push stands once its batch is handled.
fn state_of(summary: bool, due: &Due) -> State {
    if due.acked {
        State::Acked
    } else if !due.push {
        State::Quiet
    } else if summary {
        State::Late
    } else {
        State::Pushed
    }
}

/// `due` is handled: pushed (`due.push`), acked or coalesced. Moves the
/// cursor past it, records its delivery, and for a push records its time
/// for `alert_quiet`.
///
/// # Errors
///
/// SQLite failures.
pub fn done(db: &mut FleetDb, due: &Due) -> Result<()> {
    let push = due.push.then(|| due.clone());
    done_batch(db, &Batch { push, rows: vec![due.clone()], summary: false })
}

/// The push cursor and its lag (`daffy fleet status`; daffy-21a89e).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Cursor {
    /// The seq of the last row the pusher handled.
    pub seq: Seq,
    /// The `alert` and `proc_push` rows after it, which it has not handled.
    pub lag: u64,
}

/// The push cursor and how many `alert` and `proc_push` rows are past it: a
/// lag that stays up means the pusher is stuck (`daffy fleet status`).
///
/// # Errors
///
/// SQLite failures.
pub fn cursor(db: &Connection) -> Result<Cursor> {
    let seq = cursor_seq(db)?;
    let lag: i64 = db.query_row(
        "SELECT COUNT(*) FROM fleet_events WHERE kind IN ('alert', 'proc_push') AND seq > ?1",
        [seq],
        |r| r.get(0),
    )?;
    Ok(Cursor { seq: Seq(u64::try_from(seq).unwrap_or(0)), lag: u64::try_from(lag).unwrap_or(0) })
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
    let batch = Batch { push: None, rows: vec![due.clone()], summary: false };
    rejected_batch(db, &batch, error)
}

/// As [`rejected`] for a whole [`Batch`]: every row the push covered is
/// `rejected` with `error` and one more try, and the cursor moves past the
/// last, so one refused summary never holds up the rows after it. A row the
/// push did not cover keeps its own state: `acked` or `quiet`.
///
/// # Errors
///
/// SQLite failures.
pub fn rejected_batch(db: &mut FleetDb, batch: &Batch, error: &str) -> Result<()> {
    let error = clip(error.trim(), ERROR_MAX);
    db.transaction(|tx| {
        let at = tx.now().as_millis();
        for due in &batch.rows {
            let seq = i64::try_from(due.seq.get()).unwrap_or(i64::MAX);
            let (state, tries, why) = if due.push {
                (State::Rejected, 1, Some(error))
            } else {
                (state_of(false, due), 0, None)
            };
            tx.db().execute(
                "INSERT INTO alert_deliveries (seq, state, at, tries, error)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(seq) DO UPDATE SET state = excluded.state, at = excluded.at,
                   tries = tries + excluded.tries, error = excluded.error",
                params![seq, state.as_str(), at, tries, why],
            )?;
        }
        if let Some(last) = batch.rows.last() {
            let seq = i64::try_from(last.seq.get()).unwrap_or(i64::MAX);
            tx.db().execute("UPDATE alert_cursor SET seq = ?1", [seq])?;
        }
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
    /// Not pushed, on purpose: coalesced by `supervision.alert_quiet`, or
    /// folded under an open fleet outage alert (daffy-3666cd).
    Quiet,
    /// The operator acked it before the pusher got to it: never pushed
    /// (daffy-fd3dbb).
    Acked,
    /// Drained in a backlog summary, not pushed alone: it was older than
    /// [`STALE`], or another row was due with it (daffy-fd3dbb).
    Late,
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
            Self::Acked => "acked",
            Self::Late => "late",
            Self::Done => "done",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "failed" => Self::Failed,
            "rejected" => Self::Rejected,
            "pushed" => Self::Pushed,
            "quiet" => Self::Quiet,
            "acked" => Self::Acked,
            "late" => Self::Late,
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
