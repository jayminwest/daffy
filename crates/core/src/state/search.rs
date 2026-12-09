//! `search` (`core/state.md`, "search"): recall over the log and the
//! archive, on the FTS5 index of [`crate::log::fts`].
//!
//! - Each hit has a [`Label`]. `Generated` is a handoff or any event that a
//!   compaction fork wrote (R16): left out unless `include_generated`.
//! - `State` hits are deduped: all matching versions of `state.md` give one
//!   hit, the newest, with the count and time of the earlier ones.
//! - [`render`] shows each hit with its absolute time and its time relative
//!   to the search step.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use rusqlite::{Connection, OptionalExtension as _, params};

use crate::log::{Result, Source, fts};
use crate::timefmt::{Zone, absolute, both};
use crate::{Seq, Timestamp};

/// The source family of every step and event that a compaction fork writes
/// (`core/compaction.md`: fork steps have the source `compaction:<started>`).
pub const FORK_FAMILY: &str = "compaction";

/// One `search` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    /// Every word must match. There is no query syntax.
    pub text: String,
    /// Only hits at or after this time.
    pub since: Option<Timestamp>,
    /// Only hits at or before this time.
    pub until: Option<Timestamp>,
    /// Source families (`slack`, `cli`, `agentd`, ...). Empty = all.
    pub sources: Vec<String>,
    /// Include `Generated` hits (R16). Default false.
    pub include_generated: bool,
    /// At most this many hits (`limits.search_results`).
    pub limit: u32,
}

impl SearchQuery {
    /// `text` with no filters and `limit` hits.
    #[must_use]
    pub fn new(text: impl Into<String>, limit: u32) -> Self {
        Self {
            text: text.into(),
            since: None,
            until: None,
            sources: Vec::new(),
            include_generated: false,
            limit,
        }
    }
}

/// What a hit is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Label {
    /// An event in the log: inbox, model or tool text.
    Event,
    /// An archive item.
    Archive,
    /// A version of `state.md`.
    State,
    /// A handoff, or an event that a compaction fork wrote (R16).
    Generated,
}

impl Label {
    /// The rendered name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::Archive => "archive",
            Self::State => "state",
            Self::Generated => "generated",
        }
    }
}

/// The earlier versions of `state.md` that a `State` hit stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Earlier {
    /// How many.
    pub count: u32,
    /// The `ts` of the first.
    pub first: Timestamp,
}

/// One hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub seq: Seq,
    /// The original time of the event.
    pub ts: Timestamp,
    pub label: Label,
    /// The event kind.
    pub kind: String,
    pub source: Source,
    /// The matching part of the text.
    pub excerpt: String,
    /// For an archive item: when its fact was true or happened.
    pub about: Option<Timestamp>,
    /// For a `state_changed` hit: the earlier versions that also match.
    pub earlier: Option<Earlier>,
}

/// Whether an event is generated (R16): a handoff, or written by a
/// compaction fork (its source, or its step's source, is in [`FORK_FAMILY`]).
/// Archive items are never generated: they are the fork's output on purpose.
#[must_use]
pub fn label(kind: &str, source: &Source, step_source: Option<&Source>) -> Label {
    let fork =
        source.family() == FORK_FAMILY || step_source.is_some_and(|s| s.family() == FORK_FAMILY);
    match kind {
        "archive_added" => Label::Archive,
        "compaction_completed" => Label::Generated,
        _ if fork => Label::Generated,
        "state_changed" => Label::State,
        _ => Label::Event,
    }
}

/// One index row with what the filters need.
struct Row {
    seq: i64,
    ts: Timestamp,
    kind: String,
    source: Source,
    step_source: Option<Source>,
    excerpt: String,
}

impl Row {
    fn label(&self) -> Label {
        label(&self.kind, &self.source, self.step_source.as_ref())
    }
}

/// A version of `state.md` with what the filters need.
struct Version {
    seq: i64,
    ts: Timestamp,
    hash: String,
    source: Source,
    step_source: Option<Source>,
}

impl SearchQuery {
    fn keeps(&self, ts: Timestamp, label: Label, source: &Source) -> bool {
        self.since.is_none_or(|s| ts >= s)
            && self.until.is_none_or(|u| ts <= u)
            && (self.include_generated || label != Label::Generated)
            && (self.sources.is_empty() || self.sources.iter().any(|f| f == source.family()))
    }
}

fn seq(n: i64) -> Seq {
    Seq(u64::try_from(n).unwrap_or(0))
}

/// Runs `query` on `db` (a store's connection): best BM25 match first, at
/// most `query.limit` hits, every hit with its original `ts`.
///
/// # Errors
///
/// SQLite failures.
pub fn search(db: &Connection, query: &SearchQuery) -> Result<Vec<SearchHit>> {
    let fts = fts::fts_query(&query.text);
    let limit = usize::try_from(query.limit).unwrap_or(usize::MAX);
    if fts.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare_cached(
        "SELECT events_fts.rowid, e.ts, e.kind, e.source, s.source,
                snippet(events_fts, 2, '', '', '…', 32)
         FROM events_fts
         JOIN events e ON e.seq = events_fts.rowid
         LEFT JOIN events s ON s.seq = e.step_id
         WHERE events_fts MATCH ?1
         ORDER BY bm25(events_fts), events_fts.rowid",
    )?;
    let rows = stmt.query_map([fts], |r| {
        Ok(Row {
            seq: r.get(0)?,
            ts: Timestamp(r.get(1)?),
            kind: r.get(2)?,
            source: Source::new(r.get::<_, String>(3)?),
            step_source: r.get::<_, Option<String>>(4)?.map(Source::new),
            excerpt: r.get(5)?,
        })
    })?;
    let mut hits = Vec::new();
    // State rows: (seq, excerpt); their versions are deduped after the scan.
    let mut state: Vec<(i64, String)> = Vec::new();
    let mut state_at = None;
    for row in rows {
        let row = row?;
        if row.kind == "state_changed" {
            state_at.get_or_insert(hits.len());
            state.push((row.seq, row.excerpt));
            continue;
        }
        let label = row.label();
        if hits.len() < limit && query.keeps(row.ts, label, &row.source) {
            hits.push(hit(db, row, label)?);
        }
    }
    if let (Some(at), Some(h)) = (state_at, state_hit(db, query, &state)?) {
        hits.insert(at.min(hits.len()), h);
        hits.truncate(limit);
    }
    Ok(hits)
}

fn hit(db: &Connection, row: Row, label: Label) -> Result<SearchHit> {
    let about = if label == Label::Archive {
        let mut stmt = db.prepare_cached("SELECT about FROM archive WHERE item_seq = ?1")?;
        stmt.query_row([row.seq], |r| r.get::<_, Option<i64>>(0))
            .optional()?
            .flatten()
            .map(Timestamp)
    } else {
        None
    };
    Ok(SearchHit {
        seq: seq(row.seq),
        ts: row.ts,
        label,
        kind: row.kind,
        source: row.source,
        excerpt: row.excerpt,
        about,
        earlier: None,
    })
}

/// The one hit for every matching version of `state.md`: the newest version
/// that passes the filters, with the count and first time of the others.
/// A version with no `text` repeats an earlier content, so it matches when
/// a version with its hash does.
fn state_hit(
    db: &Connection,
    query: &SearchQuery,
    rows: &[(i64, String)],
) -> Result<Option<SearchHit>> {
    let mut excerpts = Vec::new();
    let mut hashes = BTreeSet::new();
    let mut hash_of =
        db.prepare_cached("SELECT hash FROM state_versions WHERE version_seq = ?1")?;
    for (seq, excerpt) in rows {
        let hash: String = hash_of.query_row([seq], |r| r.get(0))?;
        excerpts.push((hash.clone(), excerpt.clone()));
        hashes.insert(hash);
    }
    let mut stmt = db.prepare_cached(
        "SELECT v.version_seq, e.ts, e.source, s.source
         FROM state_versions v
         JOIN events e ON e.seq = v.version_seq
         LEFT JOIN events s ON s.seq = e.step_id
         WHERE v.hash = ?1",
    )?;
    let mut versions = Vec::new();
    for hash in hashes {
        let found = stmt.query_map(params![hash], |r| {
            Ok(Version {
                seq: r.get(0)?,
                ts: Timestamp(r.get(1)?),
                hash: hash.clone(),
                source: Source::new(r.get::<_, String>(2)?),
                step_source: r.get::<_, Option<String>>(3)?.map(Source::new),
            })
        })?;
        for v in found {
            let v = v?;
            let l = label("state_changed", &v.source, v.step_source.as_ref());
            if query.keeps(v.ts, l, &v.source) {
                versions.push((v, l));
            }
        }
    }
    versions.sort_by_key(|(v, _)| v.seq);
    let Some((newest, label)) = versions.pop() else { return Ok(None) };
    let excerpt =
        excerpts.into_iter().find(|(h, _)| *h == newest.hash).map(|(_, e)| e).unwrap_or_default();
    let earlier = versions.first().map(|(first, _)| Earlier {
        count: u32::try_from(versions.len()).unwrap_or(u32::MAX),
        first: first.ts,
    });
    Ok(Some(SearchHit {
        seq: seq(newest.seq),
        ts: newest.ts,
        label,
        kind: "state_changed".into(),
        source: newest.source,
        excerpt,
        about: None,
        earlier,
    }))
}

/// The tool output for `hits` of `text`: each hit with its label, absolute
/// time and time relative to `now` (the search step), in `zone`.
#[must_use]
pub fn render(text: &str, hits: &[SearchHit], now: Timestamp, zone: &Zone) -> String {
    if hits.is_empty() {
        return format!("no hits for {text:?}");
    }
    let mut out = format!("{} hits for {text:?}", hits.len());
    for (i, h) in hits.iter().enumerate() {
        let _ = write!(
            out,
            "\n\n{}. [{}] {} · {} · seq {} · {}",
            i + 1,
            h.label.as_str(),
            both(h.ts, now, zone),
            h.kind,
            h.seq,
            h.source
        );
        if let Some(about) = h.about {
            let _ = write!(out, "\n   about {}", absolute(about, zone));
        }
        if let Some(e) = h.earlier {
            let s = if e.count == 1 { "" } else { "s" };
            let _ = write!(
                out,
                "\n   also in {} earlier version{s}, first at {}",
                e.count,
                both(e.first, now, zone)
            );
        }
        for line in h.excerpt.lines() {
            out.push_str("\n   ");
            out.push_str(line);
        }
    }
    out
}
