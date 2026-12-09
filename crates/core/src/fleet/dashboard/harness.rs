//! The Harness page's reads (`fleetd/dashboard.md`, "Harness page"): the
//! runtime, the loop, the hooks and their verdicts, the definition's
//! versions.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension as _};
use serde_json::Value as Json;

use super::{Effective, Subject, ViewError, count};
use crate::fleet::definitions;
use crate::fleet::supervision::{Status, poisoned};
use crate::log::payloads::{HookPoint, PauseBy, StepKind, StepOutput, Verdict};
use crate::log::{EventKind, Store, read_on};
use crate::plugin::PluginRun;
use crate::{Seq, Timestamp, proxy};

/// The Harness page's data.
#[derive(Debug, Clone, PartialEq)]
pub struct HarnessView {
    /// The running definition's version, and the latest saved one.
    pub running: Option<u64>,
    pub latest: Option<u64>,
    /// When the running one was loaded.
    pub loaded_at: Option<Timestamp>,
    /// The last `agentd_started`: its time and binary.
    pub agentd: Option<(Timestamp, String)>,
    /// The `agentd_started` events in the replica.
    pub starts: u64,
    /// The replica's `replicated_seq` and `agent_seq`; `None` for a log
    /// that is no replica.
    pub replication: Option<(Seq, Seq)>,
    /// The status fleetd gives the subject.
    pub status: Option<Status>,
    /// The pause in force.
    pub pause: Option<Pause>,
    /// `turn_steps` (glossary): the steps of the current turn; 0 when the
    /// last turn ended.
    pub turn_steps: u32,
    /// `limits.turn_steps` and `loop.max_parallel`.
    pub turn_limit: Option<u32>,
    pub max_parallel: u32,
    /// The poisoned steps.
    pub poisoned: Vec<Seq>,
    /// One row per hook of the definition, by point.
    pub hooks: Vec<HookRow>,
    /// The last `block` or `replace` verdict.
    pub last_gate: Option<VerdictAt>,
}

/// A pause in force: the last `agent_paused` with no later resume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pause {
    pub seq: Seq,
    pub ts: Timestamp,
    /// `agentd`, `operator`, `parent`, ...
    pub by: String,
    pub reason: String,
}

/// One hook of the definition and its verdicts.
#[derive(Debug, Clone, PartialEq)]
pub struct HookRow {
    pub point: HookPoint,
    pub name: String,
    /// The hook table as the definition has it (`cmd` or `js`, `match`,
    /// `timeout`, `on_error`), as JSON.
    pub table: Json,
    pub last: Option<VerdictAt>,
    /// Its verdicts of the last 24 h, by verdict.
    pub day: BTreeMap<String, u64>,
}

/// A `hook_verdict` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerdictAt {
    pub seq: Seq,
    pub ts: Timestamp,
    pub point: HookPoint,
    pub hook: String,
    pub verdict: Verdict,
    pub reason: String,
    /// A JS hook's run (`hook_verdict.js`): its source hash, runtime,
    /// console lines and time; `None` for a `cmd` hook.
    pub js: Option<PluginRun>,
}

/// The Harness page of `subject`: its replica `store`, `fleet.db`, its
/// definition, the status fleetd gives it, and the time.
///
/// # Errors
///
/// SQLite failures; an event this binary cannot read.
pub fn harness_view(
    store: &Store,
    db: &Connection,
    subject: &Subject,
    def: &Effective,
    status: Option<Status>,
    now: Timestamp,
) -> Result<HarnessView, ViewError> {
    let r = store.db();
    let latest = if def.base.is_some() {
        None
    } else {
        definitions::latest(db, subject.path()).ok().map(|v| v.meta.version)
    };
    let loaded: Option<i64> = r
        .query_row(
            "SELECT ts FROM events WHERE kind = 'definition_loaded' ORDER BY seq DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let agentd = r
        .query_row(
            "SELECT ts, json_extract(payload, '$.binary') FROM events
             WHERE kind = 'agentd_started' ORDER BY seq DESC LIMIT 1",
            [],
            |row| {
                Ok((Timestamp(row.get(0)?), row.get::<_, Option<String>>(1)?.unwrap_or_default()))
            },
        )
        .optional()?;
    let starts: i64 =
        r.query_row("SELECT COUNT(*) FROM events WHERE kind = 'agentd_started'", [], |row| {
            row.get(0)
        })?;
    let verdicts = verdicts(r, now.as_millis() - proxy::DAY_MS)?;
    let last_gate = verdicts
        .iter()
        .rev()
        .find(|v| matches!(v.0.verdict, Verdict::Block | Verdict::Replace))
        .map(|v| v.0.clone());
    Ok(HarnessView {
        running: def.version(),
        latest,
        loaded_at: loaded.map(Timestamp),
        agentd,
        starts: count(starts),
        replication: replication(r)?,
        status,
        pause: pause(r)?,
        turn_steps: turn_steps(store)?,
        turn_limit: def.def.limits.turn_steps,
        max_parallel: def.def.loop_.max_parallel,
        poisoned: poisoned::poisoned(store.path())?,
        hooks: hooks(def, &verdicts),
        last_gate,
    })
}

/// Each `hook_verdict`, oldest first, and whether it is after `since`.
fn verdicts(db: &Connection, since: i64) -> Result<Vec<(VerdictAt, bool)>, ViewError> {
    let seqs: Vec<i64> = {
        let mut stmt =
            db.prepare("SELECT seq FROM events WHERE kind = 'hook_verdict' ORDER BY seq")?;
        stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
    };
    let mut out = Vec::with_capacity(seqs.len());
    for seq in seqs {
        for e in read_on(db, seq, seq)? {
            if let EventKind::HookVerdict(v) = e.kind {
                let at = VerdictAt {
                    seq: e.seq,
                    ts: e.ts,
                    point: v.point,
                    hook: v.hook,
                    verdict: v.verdict,
                    reason: v.reason,
                    js: v.js,
                };
                out.push((at, e.ts.as_millis() > since));
            }
        }
    }
    Ok(out)
}

fn hooks(def: &Effective, verdicts: &[(VerdictAt, bool)]) -> Vec<HookRow> {
    let mut out = Vec::new();
    for (point, list) in &def.def.hooks.points {
        for hook in list {
            let mut mine =
                verdicts.iter().filter(|(v, _)| v.point == *point && v.hook == hook.name);
            let mut day = BTreeMap::new();
            for (v, _) in mine.clone().filter(|(_, recent)| *recent) {
                *day.entry(verdict_name(v.verdict)).or_insert(0) += 1;
            }
            out.push(HookRow {
                point: *point,
                name: hook.name.clone(),
                table: serde_json::to_value(hook).unwrap_or(Json::Null),
                last: mine.next_back().map(|(v, _)| v.clone()),
                day,
            });
        }
    }
    out
}

/// A verdict's wire name, for example `block`.
fn verdict_name(v: Verdict) -> String {
    serde_json::to_value(v).ok().and_then(|j| j.as_str().map(str::to_owned)).unwrap_or_default()
}

fn replication(db: &Connection) -> rusqlite::Result<Option<(Seq, Seq)>> {
    let has: i64 = db.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'replica'",
        [],
        |r| r.get(0),
    )?;
    if has == 0 {
        return Ok(None);
    }
    db.query_row("SELECT replicated_seq, agent_seq FROM replica", [], |r| {
        Ok((Seq(count(r.get(0)?)), Seq(count(r.get(1)?))))
    })
    .optional()
}

fn pause(db: &Connection) -> Result<Option<Pause>, ViewError> {
    let last: Option<i64> = db
        .query_row(
            "SELECT seq FROM events WHERE kind IN ('agent_paused', 'agent_resumed')
             ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(seq) = last else { return Ok(None) };
    Ok(read_on(db, seq, seq)?.into_iter().find_map(|e| match e.kind {
        EventKind::AgentPaused(p) => {
            Some(Pause { seq: e.seq, ts: e.ts, by: by_name(p.by), reason: p.reason })
        }
        _ => None,
    }))
}

fn by_name(by: PauseBy) -> String {
    serde_json::to_value(by).ok().and_then(|j| j.as_str().map(str::to_owned)).unwrap_or_default()
}

/// `turn_steps` (glossary) in the context at the head: the non-fork steps
/// of the current turn, or of the last one when it ended. A model step
/// starts a turn when the model step before it asked for no tool.
fn turn_steps(store: &Store) -> Result<u32, ViewError> {
    let (mut steps, mut ended) = (0u32, true);
    for e in store.tail(store.head()?)? {
        if e.source.as_str().starts_with(crate::context::FORK_SOURCE) {
            continue;
        }
        match &e.kind {
            EventKind::StepStarted(s) if e.step_id == Some(e.seq) => {
                if matches!(s.kind, StepKind::Model) && ended {
                    steps = 0;
                }
                (steps, ended) = (steps + 1, false);
            }
            EventKind::StepCompleted(c) => match &c.output {
                StepOutput::Model(r) => ended = !has_tool_use(&r.content),
                StepOutput::Failed { .. } => ended = true,
                StepOutput::Tool(_) => {}
            },
            _ => {}
        }
    }
    Ok(steps)
}

fn has_tool_use(content: &Json) -> bool {
    content.as_array().is_some_and(|blocks| {
        blocks.iter().any(|b| b.get("type").and_then(Json::as_str) == Some("tool_use"))
    })
}

#[cfg(test)]
#[path = "harness_tests.rs"]
mod tests;
