//! Each child of an agent (`fleetd/supervision.md`, "Child status", M7): a
//! child has no row in the agents table, so fleetd reads it from its
//! parent's replica (the starts and the result items) and from its own (its
//! steps, and a subagent's projection).
//!
//! - [`read`]: one replica's part ([`Log`]), read-only.
//! - [`children`]: the pure table, at every depth, over the [`Log`] of the
//!   agent and of each subagent, and the cost of each path.
//! - [`list`]: both, with every replica under fleetd's data directory and
//!   `model_calls`, for `daffy fleet children` and the dashboard.
//! - [`running`]: how many of them run, for the dashboard's menu.
//! - [`last_step`]: a child's last committed step, which the dashboard
//!   names on a lost subsession's page.

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;

use crate::children::{ChildContext, ChildPath, Kind};
use crate::context::FORK_SOURCE;
use crate::fleet::AgentName;
use crate::{Seq, Timestamp, definition, replica};

/// One child, as `daffy fleet children` and the dashboard show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Child {
    pub path: ChildPath,
    pub kind: Kind,
    /// A subsession's context; `None` for a subagent.
    pub context: Option<ChildContext>,
    /// `running`, `done`, `failed`, `ended` or `lost` for a subsession;
    /// `paused`, `working`, `idle` or `ended` for a subagent.
    pub status: String,
    /// `None` while fleetd has no model for it: a subagent whose replica
    /// has no `definition_loaded` yet.
    pub model: Option<String>,
    /// The upstream that served its most recent call that reported one;
    /// `None` with none, and left out of the JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
    /// The steps in the child's replica.
    pub steps: u64,
    /// Its `model_calls`, and those of its descendants (the roll-up of
    /// `fleetd/model-proxy.md`, "Budgets").
    pub cost_micros: u64,
    /// A subsession's own worktree (`tools.workdir`, A12), if it has one.
    pub worktree: Option<String>,
}

/// A `subsession_started` of a log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub step_id: Seq,
    pub ts: Timestamp,
    pub context: ChildContext,
    pub model: String,
    pub worktree: Option<String>,
}

/// The `subsession:<step_id>` item of a subsession that ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub status: String,
    pub at: Timestamp,
    /// The seq of its `inbox_received` in the parent's log.
    pub seq: Seq,
}

/// A subagent of a log: its first `subagent_started`, and its
/// `subagent_ended` if one came after the last start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subagent {
    pub name: String,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
}

/// What [`children`] needs from one replica.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Log {
    pub subsessions: Vec<Started>,
    pub items: BTreeMap<Seq, Ended>,
    pub subagents: Vec<Subagent>,
    pub steps: u64,
    /// The last pause has no later resume.
    pub paused: bool,
    /// A step is in flight.
    pub working: bool,
    /// The `model` of the last `definition_loaded`.
    pub model: Option<String>,
}

fn seq(n: i64) -> Seq {
    Seq(u64::try_from(n).unwrap_or(0))
}

/// The [`Log`] of the replica at `path`; the default when there is no
/// file. Reads on a connection of its own.
///
/// # Errors
///
/// SQLite failures on a file that exists.
pub fn read(path: &Path) -> rusqlite::Result<Log> {
    read_parts(path, true)
}

/// [`read`], with only the parent's part (the starts, the items, the
/// subagents) unless `own`: its own steps, pause and model too. The
/// parent's part reads only `events`, so it needs no replica projection.
fn read_parts(path: &Path, own: bool) -> rusqlite::Result<Log> {
    if !path.exists() {
        return Ok(Log::default());
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(path, flags)?;
    let mut log = Log::default();
    let mut stmt = db.prepare(
        "SELECT json_extract(payload, '$.step_id'), ts, json_extract(payload, '$.context'),
                json_extract(payload, '$.model'), json_extract(payload, '$.worktree')
         FROM events WHERE kind = 'subsession_started' ORDER BY seq",
    )?;
    for row in stmt.query_map([], |r| {
        Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get(3)?, r.get(4)?))
    })? {
        let (id, ts, context, model, worktree) = row?;
        let context = if context == "fresh" { ChildContext::Fresh } else { ChildContext::Fork };
        let ts = Timestamp(ts);
        log.subsessions.push(Started { step_id: seq(id), ts, context, model, worktree });
    }
    let mut stmt = db.prepare(
        "SELECT CAST(substr(json_extract(payload, '$.source'), 12) AS INTEGER),
                COALESCE(json_extract(payload, '$.meta.status'), 'done'),
                COALESCE(json_extract(payload, '$.meta.ended_at'), ts), seq
         FROM events WHERE kind = 'inbox_received'
           AND json_extract(payload, '$.source') LIKE 'subsession:%' ORDER BY seq",
    )?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))? {
        let (id, status, at, at_seq) = row?;
        log.items.entry(seq(id)).or_insert(Ended { status, at: Timestamp(at), seq: seq(at_seq) });
    }
    let mut stmt = db.prepare(
        "SELECT kind, json_extract(payload, '$.name'), ts FROM events
         WHERE kind IN ('subagent_started', 'subagent_ended') ORDER BY seq",
    )?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)))? {
        let (kind, name, ts): (String, String, i64) = row?;
        let at = Timestamp(ts);
        match log.subagents.iter_mut().find(|s| s.name == name) {
            Some(s) if kind == "subagent_ended" => s.ended_at = Some(at),
            Some(s) => s.ended_at = None,
            None if kind == "subagent_started" => {
                log.subagents.push(Subagent { name, started_at: at, ended_at: None });
            }
            None => {}
        }
    }
    if !own {
        return Ok(log);
    }
    log.steps = db
        .query_row("SELECT COUNT(*) FROM steps", [], |r| r.get::<_, i64>(0))
        .map(|n| u64::try_from(n).unwrap_or(0))?;
    let last_pause: Option<String> = db
        .query_row(
            "SELECT kind FROM events WHERE kind IN ('agent_paused', 'agent_resumed')
             ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    log.paused = last_pause.as_deref() == Some("agent_paused");
    let working: Option<i64> = db
        .query_row("SELECT 1 FROM steps WHERE completed_seq IS NULL LIMIT 1", [], |r| r.get(0))
        .optional()?;
    log.working = working.is_some();
    let text: Option<String> = db
        .query_row(
            "SELECT json_extract(payload, '$.text') FROM events
             WHERE kind = 'definition_loaded' ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    log.model = text.and_then(|t| definition::parse(&t).ok()).map(|d| d.model);
    Ok(log)
}

/// The children of `agent`, at every depth (`fleetd/supervision.md`,
/// "Child status"): its subsessions and subagents, each subagent followed
/// by its own subsessions. Running children come first, then the rest
/// newest first. `logs` holds the [`Log`] of the agent and of each child
/// that has a replica; `cost` gives a path's cost in micros.
#[must_use]
pub fn children(
    agent: &AgentName,
    logs: &BTreeMap<ChildPath, Log>,
    cost: &dyn Fn(&ChildPath) -> u64,
) -> Vec<Child> {
    let root = ChildPath::from(agent);
    let mut out = Vec::new();
    for child in level(&root, logs, cost) {
        let under =
            if child.kind == Kind::Subagent { level(&child.path, logs, cost) } else { Vec::new() };
        out.push(child);
        out.extend(under);
    }
    out
}

/// The direct children of `parent`, in the order of [`children`].
fn level(
    parent: &ChildPath,
    logs: &BTreeMap<ChildPath, Log>,
    cost: &dyn Fn(&ChildPath) -> u64,
) -> Vec<Child> {
    let Some(log) = logs.get(parent) else { return Vec::new() };
    let steps = |p: &ChildPath| logs.get(p).map_or(0, |l| l.steps);
    let mut out = Vec::new();
    for s in &log.subsessions {
        let Ok(path) = parent.subsession(s.step_id) else { continue };
        let item = log.items.get(&s.step_id);
        out.push(Child {
            kind: Kind::Subsession,
            context: Some(s.context),
            status: item.map_or_else(|| "running".to_owned(), |i| i.status.clone()),
            model: Some(s.model.clone()),
            upstream: None,
            started_at: s.ts,
            ended_at: item.map(|i| i.at),
            steps: steps(&path),
            cost_micros: cost(&path),
            worktree: s.worktree.clone(),
            path,
        });
    }
    for a in &log.subagents {
        let Ok(path) = parent.subagent(&a.name) else { continue };
        let own = logs.get(&path);
        let status = match (a.ended_at, own) {
            (Some(_), _) => "ended",
            (None, Some(l)) if l.paused => "paused",
            (None, Some(l)) if l.working => "working",
            (None, _) => "idle",
        };
        out.push(Child {
            kind: Kind::Subagent,
            context: None,
            status: status.to_owned(),
            model: own.and_then(|l| l.model.clone()),
            upstream: None,
            started_at: a.started_at,
            ended_at: a.ended_at,
            steps: steps(&path),
            cost_micros: cost(&path),
            worktree: None,
            path,
        });
    }
    out.sort_by_key(|c| (c.ended_at.is_some(), std::cmp::Reverse(c.started_at)));
    out
}

/// The [`Log`] of `agent` and of each of its children at every depth that
/// has a replica under fleetd's data directory `data`; each child's own
/// part only with `own` ([`read_parts`]).
fn logs(data: &Path, agent: &AgentName, own: bool) -> rusqlite::Result<BTreeMap<ChildPath, Log>> {
    let mut logs = BTreeMap::new();
    let mut parents = vec![ChildPath::from(agent)];
    while let Some(parent) = parents.pop() {
        let log = read_parts(&replica::file(data, &parent.to_string()), own)?;
        for s in &log.subsessions {
            if let Ok(p) = parent.subsession(s.step_id) {
                let file = replica::file(data, &p.to_string());
                logs.insert(p, if own { read(&file)? } else { Log::default() });
            }
        }
        // Only an agent starts subagents: a subagent's names give none.
        parents.extend(log.subagents.iter().filter_map(|a| parent.subagent(&a.name).ok()));
        logs.insert(parent, log);
    }
    Ok(logs)
}

/// [`children`] of `agent` from the replicas under fleetd's data
/// directory `data` and the `model_calls` of `db` that started after
/// `since` (all of them with `None`). Each child's `upstream` is its most
/// recent call's after `since` that reported one.
///
/// A path's cost is its own calls and its descendants': the half-open
/// range `[?1 || '/', ?1 || '0')` (`'0'` is the byte after `'/'`), which
/// holds exactly the calls of the paths that start with `<path>/` and
/// lets SQLite read them from `model_calls_agent_time` (daffy-215b1a); a
/// `substr()` match scans.
///
/// # Errors
///
/// SQLite failures.
pub fn list(
    data: &Path,
    db: &Connection,
    agent: &AgentName,
    since: Option<Timestamp>,
) -> rusqlite::Result<Vec<Child>> {
    let logs = logs(data, agent, true)?;
    let since_ms = since.map_or(i64::MIN, Timestamp::as_millis);
    let mut costs = BTreeMap::new();
    for path in logs.keys() {
        let p = path.to_string();
        let sum: i64 = db.query_row(
            "SELECT COALESCE(SUM(cost_micros), 0) FROM model_calls
             WHERE started_at > ?2
               AND (agent = ?1 OR (agent >= ?1 || '/' AND agent < ?1 || '0'))",
            params![p, since_ms],
            |r| r.get(0),
        )?;
        costs.insert(path.clone(), u64::try_from(sum).unwrap_or(0));
    }
    let mut rows = children(agent, &logs, &|p| costs.get(p).copied().unwrap_or(0));
    for row in &mut rows {
        let path = row.path.to_string();
        row.upstream = super::status::upstream(db, &path, since).unwrap_or_default();
    }
    Ok(rows)
}

/// How many children of `agent` run, at every depth: a subsession with
/// no item, a subagent with no `subagent_ended`. It reads only the
/// parents' part of each replica.
///
/// # Errors
///
/// SQLite failures.
pub fn running(data: &Path, agent: &AgentName) -> rusqlite::Result<u64> {
    let rows = children(agent, &logs(data, agent, false)?, &|_| 0);
    Ok(u64::try_from(rows.iter().filter(|c| c.ended_at.is_none()).count()).unwrap_or(u64::MAX))
}

/// The last committed step of the replica (or log) at `path`
/// (`core/children.md`, "Lost"): the step id of its last `step_completed`
/// that is its own, not a compaction fork's, and that event's seq. `None`
/// with no file or no such step.
///
/// # Errors
///
/// SQLite failures on a file that exists.
pub fn last_step(path: &Path) -> rusqlite::Result<Option<(Seq, Seq)>> {
    if !path.exists() {
        return Ok(None);
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(path, flags)?;
    db.query_row(
        "SELECT step_id, seq FROM events
         WHERE kind = 'step_completed' AND step_id IS NOT NULL
           AND substr(source, 1, length(?1)) != ?1
         ORDER BY seq DESC LIMIT 1",
        [FORK_SOURCE],
        |r| Ok((seq(r.get(0)?), seq(r.get(1)?))),
    )
    .optional()
}
