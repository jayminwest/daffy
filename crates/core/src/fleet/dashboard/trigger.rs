//! The Trigger page's reads (`fleetd/dashboard.md`, "Trigger page"):
//! what woke the subject, what waits, its timers and its channels.

use rusqlite::{Connection, OptionalExtension as _};

use super::{Subject, ViewError};
use crate::children::Kind;
use crate::definition::Definition;
use crate::fleet::supervision::acks;
use crate::log::{EventKind, Store, read_on};
use crate::replica::read::{InboxRow, Timer, timers, waiting};
use crate::{Seq, Timestamp};

/// The waiting items the page lists at most.
const WAITING: u32 = 500;

/// The Trigger page's data.
#[derive(Debug, Clone, PartialEq)]
pub struct TriggerView {
    /// The last `inbox_delivered`: what woke the current turn or the last.
    pub woke: Option<Woke>,
    /// A step is in flight: the turn runs.
    pub working: bool,
    /// The replica's last event: when it went idle.
    pub last_event: Option<Timestamp>,
    /// The items that wait, oldest first, and how many are deferred.
    pub waiting: Vec<InboxRow>,
    pub deferred: u64,
    /// The pending timers, next first.
    pub timers: Vec<Timer>,
    /// One row per enabled channel family; none for a subsession.
    pub channels: Vec<ChannelRow>,
    /// A subsession's task: its first item.
    pub task: Option<InboxRow>,
}

/// An `inbox_delivered` and its items.
#[derive(Debug, Clone, PartialEq)]
pub struct Woke {
    pub seq: Seq,
    pub ts: Timestamp,
    pub items: Vec<InboxRow>,
}

/// An enabled channel family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelRow {
    pub family: String,
    /// The time of its open `channel_down` alert; `None`: up.
    pub down_since: Option<Timestamp>,
    /// `channels.<family>.allow_from`.
    pub allow_from: Option<Vec<String>>,
    /// The addresses of `channels.send_to` in this family.
    pub send_to: Vec<String>,
}

/// The Trigger page of `subject`: its replica `store`, `fleet.db` (its
/// open `channel_down` alerts) and its definition.
///
/// # Errors
///
/// SQLite failures; an event this binary cannot read.
pub fn trigger_view(
    store: &Store,
    db: &Connection,
    subject: &Subject,
    def: &Definition,
) -> Result<TriggerView, ViewError> {
    let r = store.db();
    let path = store.path();
    let waiting = waiting(path, WAITING)?;
    let deferred = waiting.iter().filter(|w| w.status == "deferred").count() as u64;
    let working: Option<i64> = r
        .query_row("SELECT 1 FROM steps WHERE completed_seq IS NULL LIMIT 1", [], |x| x.get(0))
        .optional()?;
    let last_event: Option<i64> = r
        .query_row("SELECT ts FROM events ORDER BY seq DESC LIMIT 1", [], |x| x.get(0))
        .optional()?;
    let subsession = subject.kind() == Kind::Subsession;
    let task = if subsession { first_item(r)? } else { None };
    Ok(TriggerView {
        woke: woke(r)?,
        working: working.is_some(),
        last_event: last_event.map(Timestamp),
        waiting,
        deferred,
        timers: if subsession { Vec::new() } else { timers(path)? },
        channels: if subsession { Vec::new() } else { channels(db, subject, def)? },
        task,
    })
}

/// The inbox row of the item `seq`, with its status.
fn row(db: &Connection, seq: i64) -> Result<Option<InboxRow>, ViewError> {
    let status: Option<String> = db
        .query_row("SELECT status FROM inbox WHERE item_seq = ?1", [seq], |r| r.get(0))
        .optional()?;
    Ok(read_on(db, seq, seq)?.into_iter().find_map(|e| match e.kind {
        EventKind::InboxReceived(item) => Some(InboxRow {
            seq: e.seq,
            ts: e.ts,
            status: status.clone().unwrap_or_default(),
            item,
        }),
        _ => None,
    }))
}

fn woke(db: &Connection) -> Result<Option<Woke>, ViewError> {
    let last: Option<i64> = db
        .query_row(
            "SELECT seq FROM events WHERE kind = 'inbox_delivered' ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(seq) = last else { return Ok(None) };
    for e in read_on(db, seq, seq)? {
        if let EventKind::InboxDelivered(d) = e.kind {
            let mut items = Vec::new();
            for item in d.items {
                items.extend(row(db, i64::try_from(item.get()).unwrap_or(i64::MAX))?);
            }
            return Ok(Some(Woke { seq: e.seq, ts: e.ts, items }));
        }
    }
    Ok(None)
}

fn first_item(db: &Connection) -> Result<Option<InboxRow>, ViewError> {
    let first: Option<i64> = db
        .query_row(
            "SELECT seq FROM events WHERE kind = 'inbox_received' ORDER BY seq LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    first.map_or(Ok(None), |seq| row(db, seq))
}

fn channels(
    db: &Connection,
    subject: &Subject,
    def: &Definition,
) -> Result<Vec<ChannelRow>, ViewError> {
    let path = subject.path().to_string();
    let down: Vec<(String, Timestamp)> = acks::open(db, Some(&path))?
        .into_iter()
        .filter(|o| o.alert.code == "channel_down")
        .filter_map(|o| {
            let family = o.alert.text.strip_prefix("channel ")?.split(' ').next()?.to_owned();
            Some((family, o.ts))
        })
        .collect();
    Ok(def
        .channels
        .enabled
        .iter()
        .map(|family| {
            let prefix = format!("{family}:");
            ChannelRow {
                family: family.clone(),
                down_since: down.iter().filter(|(f, _)| f == family).map(|(_, t)| *t).min(),
                allow_from: def.channels.families.get(family).and_then(|f| f.allow_from.clone()),
                send_to: def
                    .channels
                    .send_to
                    .iter()
                    .filter(|a| *a == family || a.starts_with(&prefix))
                    .cloned()
                    .collect(),
            }
        })
        .collect())
}

#[cfg(test)]
#[path = "trigger_tests.rs"]
mod tests;
