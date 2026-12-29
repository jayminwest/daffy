//! The Context page's reads (`fleetd/dashboard.md`, "Context page"): the
//! request as `build` gives it at the replica's head, its size, the head's
//! compaction, the prefix inputs the next compaction changes, `state.md`
//! and the files in view. No model call.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension as _};
use serde_json::Value as Json;

use super::model::head_prefix;
use super::{ViewError, count};
use crate::context::{self, FORK_SOURCE, Start};
use crate::definition::{Definition, Reasoning};
use crate::files;
use crate::log::payloads::{CompactionTokens, Outcome, StepKind, StepOutput};
use crate::log::{Event, EventKind, Store, read_on};
use crate::provider::{Role, estimate, estimate_messages};
use crate::replica::read::waiting;
use crate::tools::FileView;
use crate::{Seq, Timestamp, compaction};

/// The pending items an envelope part reads at most.
const ENVELOPE_ITEMS: u32 = 1000;

/// The Context page's data.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextView {
    /// The replica's head.
    pub head: Seq,
    /// What set it.
    pub start: Option<HeadInfo>,
    /// The request's parts, in request order: `tools`, the system blocks
    /// (`identity`, `state`, `handoff`; with a context function its 1 to 3
    /// blocks, `system 1` to `system 3`), `tail`, then `envelope` (the
    /// items an envelope would deliver now: not in the request yet). Empty
    /// without a prefix.
    pub parts: Vec<Part>,
    /// The system blocks are a context function's (`Prefix.system`),
    /// rendered at the head's compaction.
    pub function: bool,
    /// The prefix's `cache_ttl`: each breakpoint's.
    pub cache_ttl: Option<String>,
    /// `context::size()`: what compaction checks.
    pub tokens: u64,
    pub compact_at: u64,
    pub max_tokens: u64,
    pub keep_tokens: u64,
    /// `compaction_failed` events after the head was set.
    pub failures: u64,
    /// The `compaction_started` of a compaction that runs.
    pub running: Option<Seq>,
    /// The prefix's definition version, and each prefix input the running
    /// definition changes at the next compaction.
    pub prefix_version: Option<String>,
    pub next: Vec<NextChange>,
    pub state: Option<StateInfo>,
    /// `state.md`'s path in the running definition.
    pub state_path: String,
    /// The last view of each file in the context, by path, and the seq of
    /// the `step_completed` that holds it.
    pub views: BTreeMap<String, FileView>,
    pub seen: BTreeMap<String, Seq>,
}

/// The event that set the head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadInfo {
    /// Its `compaction_completed` (or a subsession's `subsession_seeded`).
    pub seq: Seq,
    pub ts: Timestamp,
    /// The compaction's reason (`init`, `threshold`, ...); `seeded` for a
    /// seed.
    pub reason: String,
    /// The tokens it found and left; `None` for a seed, a compaction with
    /// no fork, and one from before they were recorded.
    pub tokens: Option<CompactionTokens>,
}

/// One part of the request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub name: String,
    pub bytes: u64,
    /// `provider::estimate(bytes)`.
    pub tokens: u64,
    /// A cache breakpoint follows it (`core/context.md`, "Cache
    /// breakpoints").
    pub breakpoint: bool,
    pub text: String,
}

/// A prefix input whose value in the running definition differs from the
/// head's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextChange {
    /// `model`, `thinking`, `reasoning` or `identity`.
    pub input: &'static str,
    pub head: String,
    pub next: String,
}

/// The `state.md` version of the replica.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateInfo {
    /// Its `state_changed`.
    pub seq: Seq,
    pub ts: Timestamp,
    pub size: u64,
    /// `limits.state_bytes`.
    pub limit: u64,
    /// `step` or `external`.
    pub cause: String,
    pub text: String,
}

/// One block of the tail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailBlock {
    pub seq: Seq,
    pub role: Role,
    /// `assistant`, `tool_result <tool>` or `envelope`.
    pub block: String,
    pub tokens: u64,
    pub first_line: String,
}

/// The Context page of the replica `store` with the running definition
/// `def`.
///
/// # Errors
///
/// A stored prefix or blob that is bad; SQLite failures.
pub fn context_view(store: &Store, def: &Definition) -> Result<ContextView, ViewError> {
    let head = store.head()?;
    let db = store.db();
    let start = match context::start_at(store, head) {
        Ok(s) => Some((head_info(db, &s)?, s.prefix())),
        Err(context::ContextError::NoPrefix { .. }) => None,
        Err(e) => return Err(e.into()),
    };
    let (start, sent) = start.unzip();
    let function = sent.as_ref().is_some_and(|p| p.system.is_some());
    let (parts, tokens) = if start.is_some() {
        (parts(store, head, def, function)?, context::size(store, head, def)?)
    } else {
        (Vec::new(), 0)
    };
    let prefix = head_prefix(store)?;
    let next = prefix.as_ref().map(|p| next_changes(p, def)).unwrap_or_default();
    let set_at = start.as_ref().map_or(0, |s| s.seq.get());
    let c = &def.compaction;
    let files = files::context(store.path())?;
    Ok(ContextView {
        head,
        start,
        parts,
        function,
        cache_ttl: sent.map(|p| p.cache_ttl),
        tokens,
        compact_at: c.compact_at,
        max_tokens: c.max_tokens,
        keep_tokens: c.keep_tokens,
        failures: failures(db, set_at)?,
        running: running(db)?,
        prefix_version: prefix.map(|p| p.definition),
        next,
        state: state(db, def)?,
        state_path: files::state_path(def),
        views: files.views,
        seen: files.seen,
    })
}

fn len(s: &str) -> u64 {
    u64::try_from(s.len()).unwrap_or(u64::MAX)
}

/// The request's parts; `function`: its system blocks are a context
/// function's.
fn parts(
    store: &Store,
    head: Seq,
    def: &Definition,
    function: bool,
) -> Result<Vec<Part>, ViewError> {
    let req = context::build(store, head, def.max_tokens)?;
    let tail = serde_json::to_string(&req.messages).unwrap_or_default();
    let pending: Vec<String> = waiting(store.path(), ENVELOPE_ITEMS)?
        .into_iter()
        .filter(|r| r.status == "pending")
        .map(|r| r.item.body)
        .collect();
    let part = |name: &str, text: String, breakpoint| Part {
        name: name.to_owned(),
        bytes: len(&text),
        tokens: estimate(len(&text), &def.provider),
        breakpoint,
        text,
    };
    let mut parts = vec![part("tools", req.tools.get().to_owned(), false)];
    // Breakpoints after block 1 and after the last (`core/context.md`,
    // "Cache breakpoints"), whoever rendered the blocks.
    let blocks = &req.system.blocks;
    for (i, text) in blocks.iter().enumerate() {
        let name = match (function, i) {
            (false, 0) => "identity".to_owned(),
            (false, 1) => "state".to_owned(),
            (false, 2) => "handoff".to_owned(),
            (_, i) => format!("system {}", i + 1),
        };
        parts.push(part(&name, text.clone(), i == 0 || i + 1 == blocks.len()));
    }
    parts.push(part("tail", tail, !req.messages.is_empty()));
    parts.push(part("envelope", pending.join("\n\n"), false));
    Ok(parts)
}

fn head_info(db: &Connection, start: &Start) -> Result<HeadInfo, ViewError> {
    let seq = start.seq();
    let at = i64::try_from(seq.get()).unwrap_or(i64::MAX);
    let ts = read_on(db, at, at)?.first().map_or(Timestamp(0), |e| e.ts);
    let tokens = match start {
        Start::Seeded { .. } => None,
        Start::Compacted { completed, .. } => completed.tokens,
    };
    let reason = match start {
        Start::Seeded { .. } => "seeded".to_owned(),
        Start::Compacted { completed, .. } => {
            let s = i64::try_from(completed.started.get()).unwrap_or(i64::MAX);
            read_on(db, s, s)?
                .into_iter()
                .find_map(|e| match e.kind {
                    EventKind::CompactionStarted(c) => serde_json::to_value(c.reason).ok(),
                    _ => None,
                })
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default()
        }
    };
    Ok(HeadInfo { seq, ts, reason, tokens })
}

fn failures(db: &Connection, after: u64) -> rusqlite::Result<u64> {
    let after = i64::try_from(after).unwrap_or(i64::MAX);
    db.query_row(
        "SELECT COUNT(*) FROM events WHERE kind = 'compaction_failed' AND seq > ?1",
        [after],
        |r| r.get(0),
    )
    .map(count)
}

/// The last `compaction_started`, when no `compaction_completed` or
/// `compaction_failed` follows it.
fn running(db: &Connection) -> rusqlite::Result<Option<Seq>> {
    let last: Option<(i64, String)> = db
        .query_row(
            "SELECT seq, kind FROM events WHERE kind IN
               ('compaction_started', 'compaction_completed', 'compaction_failed')
             ORDER BY seq DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(last.filter(|(_, k)| k == "compaction_started").map(|(s, _)| Seq(count(s))))
}

/// The prefix inputs that `def` renders otherwise than `prefix`
/// (`core/context.md`, "Prefix source"). The tools array is the binary's
/// (O17), which fleetd does not have: it is not compared.
fn next_changes(prefix: &crate::log::payloads::Prefix, def: &Definition) -> Vec<NextChange> {
    let shown = |v: Option<&Json>| v.map_or_else(|| "(none)".to_owned(), Json::to_string);
    let identity = compaction::identity(def, slack_bot(&prefix.identity));
    let mut out = Vec::new();
    if prefix.model.0 != def.model {
        out.push(NextChange {
            input: "model",
            head: prefix.model.0.clone(),
            next: def.model.clone(),
        });
    }
    if prefix.thinking != def.thinking {
        let (head, next) = (shown(prefix.thinking.as_ref()), shown(def.thinking.as_ref()));
        out.push(NextChange { input: "thinking", head, next });
    }
    if prefix.reasoning != def.reasoning {
        let level = |r: Option<Reasoning>| r.map_or_else(|| "(none)".to_owned(), |l| l.to_string());
        let (head, next) = (level(prefix.reasoning), level(def.reasoning));
        out.push(NextChange { input: "reasoning", head, next });
    }
    if prefix.identity != identity {
        let (head, next) = first_difference(&prefix.identity, &identity);
        out.push(NextChange { input: "identity", head, next });
    }
    out
}

/// The first line at which texts `a` and `b` differ, of each (`(none)`
/// past its end): an identity can be kilobytes, and the lines before
/// that one are the same in both.
fn first_difference(a: &str, b: &str) -> (String, String) {
    let (mut a, mut b) = (a.lines(), b.lines());
    loop {
        match (a.next(), b.next()) {
            (Some(x), Some(y)) if x == y => {}
            (None, None) => return (String::new(), String::new()),
            (x, y) => {
                let shown = |l: Option<&str>| l.map_or_else(|| "(none)".to_owned(), str::to_owned);
                return (shown(x), shown(y));
            }
        }
    }
}

/// The bot's Slack user id that an identity text names, if any.
fn slack_bot(identity: &str) -> Option<&str> {
    let rest = identity.split("Slack user ids: yours is ").nth(1)?;
    rest.split(", ").next()
}

fn state(db: &Connection, def: &Definition) -> Result<Option<StateInfo>, ViewError> {
    let row: Option<(i64, i64, String)> = db
        .query_row(
            "SELECT version_seq, size, cause FROM state_versions ORDER BY version_seq DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((seq, size, cause)) = row else { return Ok(None) };
    let ts = read_on(db, seq, seq)?.first().map_or(Timestamp(0), |e| e.ts);
    let seq = Seq(count(seq));
    Ok(Some(StateInfo {
        seq,
        ts,
        size: count(size),
        limit: def.limits.state_bytes.bytes(),
        cause,
        text: crate::state::text(db, seq)?,
    }))
}

/// The tail's blocks before `before` (from the newest when `None`),
/// newest first, at most `limit`: each model response, tool result and
/// envelope the request renders, with its tokens.
///
/// # Errors
///
/// As [`context_view`].
pub fn tail(
    store: &Store,
    def: &Definition,
    before: Option<Seq>,
    limit: u32,
) -> Result<Vec<TailBlock>, ViewError> {
    let events = store.tail(store.head()?)?;
    let mut out = Vec::new();
    for e in events.iter().rev() {
        if out.len() >= limit as usize {
            break;
        }
        if before.is_some_and(|b| e.seq >= b) || e.source.as_str().starts_with(FORK_SOURCE) {
            continue;
        }
        let Some((role, block)) = block_of(&events, e) else { continue };
        let messages = context::render_tail(store, std::slice::from_ref(e))?;
        let first_line = first_text(&messages).lines().next().unwrap_or_default().to_owned();
        out.push(TailBlock {
            seq: e.seq,
            role,
            block,
            tokens: estimate_messages(&messages, &def.provider),
            first_line,
        });
    }
    Ok(out)
}

/// The role and block name of an event the tail renders; `None` for one
/// it does not.
fn block_of(events: &[Event], e: &Event) -> Option<(Role, String)> {
    match &e.kind {
        EventKind::InboxDelivered(_) => Some((Role::User, "envelope".to_owned())),
        EventKind::StepCompleted(c) => match &c.output {
            StepOutput::Model(_) if c.outcome == Outcome::Ok => {
                Some((Role::Assistant, "assistant".to_owned()))
            }
            StepOutput::Tool(_) => {
                let tool = events.iter().find_map(|s| match &s.kind {
                    EventKind::StepStarted(st) if Some(s.seq) == e.step_id => match &st.kind {
                        StepKind::Tool { name, .. } => Some(name.clone()),
                        StepKind::Model => None,
                    },
                    _ => None,
                });
                Some((Role::User, format!("tool_result {}", tool.unwrap_or_default())))
            }
            _ => None,
        },
        _ => None,
    }
}

/// The first text in `messages`: a `text` block's, a tool result's.
fn first_text(messages: &[crate::provider::Message]) -> String {
    for block in messages.iter().flat_map(|m| &m.content) {
        if let Some(t) = block.get("text").and_then(Json::as_str) {
            return t.trim().to_owned();
        }
        if let Some(c) = block.get("content") {
            return c.as_str().map_or_else(|| first_text_json(c), |t| t.trim().to_owned());
        }
    }
    String::new()
}

fn first_text_json(v: &Json) -> String {
    v.as_array()
        .and_then(|a| a.iter().find_map(|b| b.get("text").and_then(Json::as_str)))
        .unwrap_or_default()
        .trim()
        .to_owned()
}

#[cfg(test)]
#[path = "context_tests.rs"]
mod tests;
