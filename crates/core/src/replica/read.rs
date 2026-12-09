//! The dashboard's reads of one agent's replica (`fleetd/dashboard.md`,
//! "Sources", "Agent log page", "Agent inbox page"): the log, one event and
//! its blobs, the last event, the inbox items (those that wait, one page of
//! all, the summary and the last envelope) and the timers. Each opens the
//! file read-only, because the replication feature is its one writer. An
//! agent with no replica file yet has none of them.

use std::fmt::Write as _;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params_from_iter};

use crate::log::payloads::InboxItem;
use crate::log::{Event, EventKind, LogError, Source, fts, read_on, row_on};
use crate::{Hash, Seq, Timestamp};

/// The agent log page's filters: an event matches both.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogFilter {
    /// Only these kinds; every kind when empty.
    pub kinds: Vec<String>,
    /// Every word in the event's search text (`core/log.md`, "Search
    /// index"); every event when blank.
    pub text: String,
}

/// A blob an event refers to: its first bytes, up to the reader's limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    pub hash: Hash,
    pub size: u64,
    pub head: Vec<u8>,
}

/// An inbox item and its status in the `inbox` projection (`pending`,
/// `deferred`, `delivered` or `dropped`).
#[derive(Debug, Clone, PartialEq)]
pub struct InboxRow {
    /// The item's id: the seq of its `inbox_received`.
    pub seq: Seq,
    /// When the agent received it.
    pub ts: Timestamp,
    pub status: String,
    pub item: InboxItem,
}

/// One page of the agent's inbox items, newest first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InboxPage {
    pub items: Vec<InboxRow>,
    /// Items older than the page's last one exist.
    pub older: bool,
    /// Every item in the replica.
    pub total: u64,
}

/// The agent inbox page's summary of the `inbox` projection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxSummary {
    /// The items that wait (`pending` and `deferred`), as the menu counts.
    pub waiting: u64,
    /// Those of them the wake decision deferred.
    pub deferred: u64,
    /// The items received since the summary's start.
    pub received: u64,
    /// Those by source family (`slack`, `timer`, ...): most first, then by
    /// name.
    pub families: Vec<(String, u64)>,
    /// Those the wake decision dropped.
    pub dropped: u64,
    /// The last `inbox_delivered`.
    pub last: Option<Delivered>,
}

/// An `inbox_delivered`: the envelope the agent's context got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivered {
    pub seq: Seq,
    pub ts: Timestamp,
    /// The items in it, in seq order.
    pub items: Vec<Seq>,
    /// The rendered envelope.
    pub text: String,
}

/// A timer that has not fired or been cancelled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timer {
    /// The seq of its `timer_set`.
    pub seq: Seq,
    pub fire_at: Timestamp,
    pub repeat: Option<String>,
    pub reason: String,
}

fn open(path: &Path) -> Result<Option<Connection>, LogError> {
    if !path.exists() {
        return Ok(None);
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Ok(Some(Connection::open_with_flags(path, flags)?))
}

fn int(seq: Seq) -> i64 {
    i64::try_from(seq.get()).unwrap_or(i64::MAX)
}

fn seq_of(n: i64) -> Seq {
    Seq(u64::try_from(n).unwrap_or(0))
}

/// The events before `before` (from the last when `None`) that match
/// `filter`, newest first, at most `limit`.
///
/// # Errors
///
/// [`LogError::TooNew`] or [`LogError::BadPayload`] for an event this
/// binary cannot read; SQLite failures.
pub fn log_page(
    path: &Path,
    filter: &LogFilter,
    before: Option<Seq>,
    limit: u32,
) -> Result<Vec<Event>, LogError> {
    let Some(db) = open(path)? else { return Ok(Vec::new()) };
    let mut sql = String::from("SELECT seq FROM events WHERE seq < ?");
    let mut args: Vec<rusqlite::types::Value> = vec![before.map_or(i64::MAX, int).into()];
    let words = fts::fts_query(&filter.text);
    if !words.is_empty() {
        sql.push_str(" AND seq IN (SELECT rowid FROM events_fts WHERE events_fts MATCH ?)");
        args.push(words.into());
    }
    if !filter.kinds.is_empty() {
        let marks = vec!["?"; filter.kinds.len()].join(", ");
        let _ = write!(sql, " AND kind IN ({marks})");
        args.extend(filter.kinds.iter().map(|k| k.clone().into()));
    }
    sql.push_str(" ORDER BY seq DESC LIMIT ?");
    args.push(i64::from(limit).into());
    let seqs: Vec<i64> = {
        let mut stmt = db.prepare(&sql)?;
        stmt.query_map(params_from_iter(args), |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
    };
    let mut out = Vec::with_capacity(seqs.len());
    for seq in seqs {
        out.extend(read_on(&db, seq, seq)?);
    }
    Ok(out)
}

/// Event `seq`, with the blob it refers to (the first `max` bytes);
/// `None` when the replica has no such event.
///
/// # Errors
///
/// As [`log_page`].
pub fn event(path: &Path, seq: Seq, max: u64) -> Result<Option<(Event, Vec<Blob>)>, LogError> {
    let Some(db) = open(path)? else { return Ok(None) };
    let Some(row) = row_on(&db, seq)? else { return Ok(None) };
    let event = row.event()?;
    let mut blobs = Vec::new();
    if let Some(hash) = row.blob()? {
        let max = i64::try_from(max).unwrap_or(i64::MAX);
        let found: Option<(i64, Vec<u8>)> = db
            .query_row(
                "SELECT size, substr(bytes, 1, ?2) FROM blobs WHERE hash = ?1",
                rusqlite::params![hash.as_str(), max],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((size, head)) = found {
            blobs.push(Blob { hash, size: u64::try_from(size).unwrap_or(0), head });
        }
    }
    Ok(Some((event, blobs)))
}

/// The kind and time of the replica's last event.
///
/// # Errors
///
/// SQLite failures on a replica file that exists.
pub fn last(path: &Path) -> Result<Option<(String, Timestamp)>, LogError> {
    let Some(db) = open(path)? else { return Ok(None) };
    let last = db
        .query_row("SELECT kind, ts FROM events ORDER BY seq DESC LIMIT 1", [], |r| {
            Ok((r.get(0)?, Timestamp(r.get(1)?)))
        })
        .optional()?;
    Ok(last)
}

/// The inbox items that wait for the agent, oldest first, at most `limit`
/// (the `inbox` projection of `core/inbox.md`).
///
/// # Errors
///
/// As [`log_page`].
pub fn waiting(path: &Path, limit: u32) -> Result<Vec<InboxRow>, LogError> {
    let Some(db) = open(path)? else { return Ok(Vec::new()) };
    let sql = "SELECT item_seq, status FROM inbox WHERE status IN ('pending', 'deferred')
               ORDER BY item_seq LIMIT ?1";
    inbox_rows(&db, sql, &[i64::from(limit)])
}

/// The inbox items before `before` (from the newest when `None`), newest
/// first, at most `limit`, whether older ones exist, and the count of
/// every item.
///
/// # Errors
///
/// As [`log_page`].
pub fn inbox_page(path: &Path, before: Option<Seq>, limit: u32) -> Result<InboxPage, LogError> {
    let Some(db) = open(path)? else { return Ok(InboxPage::default()) };
    let sql = "SELECT item_seq, status FROM inbox WHERE item_seq < ?1
               ORDER BY item_seq DESC LIMIT ?2";
    // One more than the page: it shows that older items exist.
    let mut items = inbox_rows(&db, sql, &[before.map_or(i64::MAX, int), i64::from(limit) + 1])?;
    let older = items.len() > limit as usize;
    items.truncate(limit as usize);
    let total: i64 = db.query_row("SELECT COUNT(*) FROM inbox", [], |r| r.get(0))?;
    Ok(InboxPage { items, older, total: u64::try_from(total).unwrap_or(0) })
}

/// The rows `(item_seq, status)` of `sql`, each with its `inbox_received`.
fn inbox_rows(db: &Connection, sql: &str, args: &[i64]) -> Result<Vec<InboxRow>, LogError> {
    let rows: Vec<(i64, String)> = {
        let mut stmt = db.prepare(sql)?;
        stmt.query_map(params_from_iter(args), |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    let mut out = Vec::with_capacity(rows.len());
    for (seq, status) in rows {
        for e in read_on(db, seq, seq)? {
            if let EventKind::InboxReceived(item) = e.kind {
                out.push(InboxRow { seq: e.seq, ts: e.ts, status: status.clone(), item });
            }
        }
    }
    Ok(out)
}

/// The inbox's summary: the items that wait, those received from `since`
/// on (by source family, and those dropped), and the last delivery.
///
/// # Errors
///
/// As [`log_page`].
pub fn inbox_summary(path: &Path, since: Timestamp) -> Result<InboxSummary, LogError> {
    let Some(db) = open(path)? else { return Ok(InboxSummary::default()) };
    let mut s = InboxSummary::default();
    let rows: Vec<(String, String, i64, i64)> = {
        let mut stmt = db.prepare(
            "SELECT source, status, COUNT(*), SUM(received >= ?1) FROM inbox
             GROUP BY source, status",
        )?;
        let rows = stmt
            .query_map([since.as_millis()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (source, status, all, recent) in rows {
        let (all, recent) = (u64::try_from(all).unwrap_or(0), u64::try_from(recent).unwrap_or(0));
        match status.as_str() {
            "pending" => s.waiting += all,
            "deferred" => (s.waiting, s.deferred) = (s.waiting + all, s.deferred + all),
            "dropped" => s.dropped += recent,
            _ => {}
        }
        if recent == 0 {
            continue;
        }
        s.received += recent;
        let family = Source::new(source).family().to_owned();
        match s.families.iter_mut().find(|(f, _)| *f == family) {
            Some((_, n)) => *n += recent,
            None => s.families.push((family, recent)),
        }
    }
    s.families.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let last: Option<i64> =
        db.query_row("SELECT MAX(seq) FROM events WHERE kind = 'inbox_delivered'", [], |r| {
            r.get(0)
        })?;
    for e in last.map(|seq| read_on(&db, seq, seq)).transpose()?.unwrap_or_default() {
        if let EventKind::InboxDelivered(d) = e.kind {
            s.last = Some(Delivered { seq: e.seq, ts: e.ts, items: d.items, text: d.text });
        }
    }
    Ok(s)
}

/// The pending timers, next first (the `timers` projection).
///
/// # Errors
///
/// SQLite failures on a replica file that exists.
pub fn timers(path: &Path) -> Result<Vec<Timer>, LogError> {
    let Some(db) = open(path)? else { return Ok(Vec::new()) };
    let mut stmt = db.prepare(
        "SELECT timer_seq, fire_at, repeat, reason FROM timers WHERE status = 'pending'
         ORDER BY fire_at, timer_seq",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Timer {
            seq: seq_of(r.get(0)?),
            fire_at: Timestamp(r.get(1)?),
            repeat: r.get(2)?,
            reason: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
#[path = "read_tests.rs"]
mod tests;
