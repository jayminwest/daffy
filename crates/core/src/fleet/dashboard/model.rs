//! The Model page's reads (`fleetd/dashboard.md`, "Model page"): the
//! model in the prefix and in the definition, and the subject's
//! `model_calls` (`fleetd/model-proxy.md`): usage by path, budget, calls.

use std::time::Duration;

use rusqlite::{Connection, OptionalExtension as _, params};
use serde_json::Value as Json;

use super::{Subject, ViewError, count};
use crate::context::{self, ContextError};
use crate::definition::Definition;
use crate::fleet::supervision::{self, status::Usage};
use crate::log::Store;
use crate::log::payloads::Prefix;
use crate::units::Usd;
use crate::{Seq, Timestamp, proxy};

/// The calls the page lists.
const CALLS: u32 = 50;

/// The Model page's data.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelView {
    /// The model and thinking of the prefix at the head: what the model
    /// gets now. `None` before the first compaction.
    pub prefix_model: Option<String>,
    pub prefix_thinking: Option<Json>,
    /// The running definition's.
    pub model: String,
    pub thinking: Option<Json>,
    pub max_tokens: u32,
    pub cache_ttl: Duration,
    pub upstream: String,
    /// The model steps of the subject's log in the last 24 h that stopped at
    /// `max_tokens`: a `max_tokens` too low shows here.
    pub cuts: u32,
    /// The upstreams the proxy answered the subject's calls with in the
    /// last 24 h.
    pub upstreams: Vec<String>,
    /// The last 24 h: the subject's row first, then each descendant that
    /// called.
    pub usage: Vec<PathUsage>,
    /// Their sum: what the budget counts.
    pub total: Usage,
    pub budget: Budget,
    /// The subject's own last calls, newest first.
    pub calls: Vec<Call>,
}

impl ModelView {
    /// The definition's model or thinking differs from the prefix's: the
    /// next compaction changes it.
    #[must_use]
    pub fn next_compaction(&self) -> bool {
        self.prefix_model.as_ref().is_some_and(|m| *m != self.model)
            || (self.prefix_model.is_some() && self.prefix_thinking != self.thinking)
    }

    /// The children's share of the 24 h cost, in millionths of USD.
    #[must_use]
    pub fn children_cost(&self) -> u64 {
        self.usage.iter().skip(1).map(|u| u.usage.cost_micros).sum()
    }
}

/// One path's calls of the last 24 h.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathUsage {
    pub path: String,
    pub usage: Usage,
}

/// The budget's state (`fleetd/model-proxy.md`, "Budgets").
#[derive(Debug, Clone, PartialEq)]
pub struct Budget {
    /// `limits.daily_cost`; `None`: no budget.
    pub daily_cost: Option<Usd>,
    /// The 24 h cost with the children's, millionths of USD.
    pub cost_micros: u64,
    /// That cost over `daily_cost`.
    pub share: Option<f64>,
    /// `limits.budget_resume`.
    pub resume: String,
    /// The subject's open hold and its reason; `None`: `ok`.
    pub hold: Option<String>,
    /// The fleet budget (micros) and the fleet's 24 h cost.
    pub fleet_budget: Option<u64>,
    pub fleet_cost_micros: u64,
}

/// One `model_calls` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub started_at: Timestamp,
    pub step_id: Seq,
    pub model: String,
    pub upstream: Option<String>,
    /// The upstream's HTTP status; `None` while it runs or when refused.
    pub status: Option<u16>,
    /// The proxy's refusal code.
    pub refused: Option<String>,
    pub input_tokens: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output_tokens: u64,
    pub cost_micros: u64,
    pub duration_ms: Option<u64>,
}

/// The prefix at the replica's head; `None` when no event sets it yet.
pub(super) fn head_prefix(store: &Store) -> Result<Option<Prefix>, ViewError> {
    match context::start_at(store, store.head()?) {
        Ok(start) => Ok(Some(start.prefix())),
        Err(ContextError::NoPrefix { .. }) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The Model page of `subject`: its replica `store`, `fleet.db`, the
/// definition it runs and the time.
///
/// # Errors
///
/// A prefix that cannot be read; SQLite failures.
pub fn model_view(
    store: &Store,
    db: &Connection,
    subject: &Subject,
    def: &Definition,
    now: Timestamp,
) -> Result<ModelView, ViewError> {
    let prefix = head_prefix(store)?;
    let path = subject.path().to_string();
    let since = now.as_millis() - proxy::DAY_MS;
    let usage = usage(db, &path, since)?;
    let total = usage.iter().fold(Usage::default(), |t, u| add(t, u.usage));
    let upstreams = {
        let mut stmt = db.prepare(
            "SELECT DISTINCT upstream FROM model_calls
             WHERE agent = ?1 AND started_at > ?2 AND upstream IS NOT NULL ORDER BY upstream",
        )?;
        stmt.query_map(params![path, since], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
    };
    let budget = budget(db, &path, def, total.cost_micros, since)?;
    Ok(ModelView {
        prefix_model: prefix.as_ref().map(|p| p.model.0.clone()),
        prefix_thinking: prefix.and_then(|p| p.thinking),
        model: def.model.clone(),
        thinking: def.thinking.clone(),
        max_tokens: def.max_tokens,
        cache_ttl: def.cache_ttl,
        upstream: def.provider.upstream.clone(),
        cuts: cuts(store, since)?,
        upstreams,
        usage,
        total,
        budget,
        calls: calls(db, &path)?,
    })
}

fn add(a: Usage, b: Usage) -> Usage {
    Usage {
        calls: a.calls + b.calls,
        cost_micros: a.cost_micros + b.cost_micros,
        input_tokens: a.input_tokens + b.input_tokens,
        output_tokens: a.output_tokens + b.output_tokens,
        cache_read: a.cache_read + b.cache_read,
        cache_write: a.cache_write + b.cache_write,
    }
}

/// The calls of `path` and its descendants after `since`, by path: `path`
/// first (with no calls, a zero row), then the rest by name. The range
/// is [`supervision::status::usage`]'s.
fn usage(db: &Connection, path: &str, since: i64) -> rusqlite::Result<Vec<PathUsage>> {
    let mut stmt = db.prepare(
        "SELECT agent, COUNT(*), COALESCE(SUM(cost_micros), 0), COALESCE(SUM(input_tokens), 0),
                COALESCE(SUM(output_tokens), 0), COALESCE(SUM(cache_read), 0),
                COALESCE(SUM(cache_write), 0)
         FROM model_calls WHERE started_at > ?2
           AND (agent = ?1 OR (agent >= ?1 || '/' AND agent < ?1 || '0'))
         GROUP BY agent ORDER BY agent",
    )?;
    let rows = stmt.query_map(params![path, since], |r| {
        Ok(PathUsage {
            path: r.get(0)?,
            usage: Usage {
                calls: count(r.get(1)?),
                cost_micros: count(r.get(2)?),
                input_tokens: count(r.get(3)?),
                output_tokens: count(r.get(4)?),
                cache_read: count(r.get(5)?),
                cache_write: count(r.get(6)?),
            },
        })
    })?;
    let mut out: Vec<PathUsage> = rows.collect::<rusqlite::Result<_>>()?;
    let own = match out.iter().position(|u| u.path == path) {
        Some(i) => out.remove(i),
        None => PathUsage { path: path.to_owned(), usage: Usage::default() },
    };
    out.insert(0, own);
    Ok(out)
}

fn budget(
    db: &Connection,
    path: &str,
    def: &Definition,
    cost_micros: u64,
    since: i64,
) -> Result<Budget, ViewError> {
    #[expect(clippy::cast_precision_loss, reason = "a ratio of USD amounts")]
    let share = def.limits.daily_cost.filter(|d| d.0 > 0).map(|d| cost_micros as f64 / d.0 as f64);
    let fleet_budget: Option<i64> = db
        .query_row("SELECT fleet_budget FROM fleet_state", [], |r| r.get(0))
        .optional()?
        .flatten();
    let fleet_cost: i64 = db.query_row(
        "SELECT COALESCE(SUM(cost_micros), 0) FROM model_calls WHERE started_at > ?1",
        [since],
        |r| r.get(0),
    )?;
    Ok(Budget {
        daily_cost: def.limits.daily_cost,
        cost_micros,
        share,
        resume: def.limits.budget_resume.clone(),
        hold: supervision::held(db, path)?,
        fleet_budget: fleet_budget.map(count),
        fleet_cost_micros: count(fleet_cost),
    })
}

/// The model steps of the replica that stopped at `max_tokens` since
/// `since` (`core/provider.md`, "Stop reasons"): a `max_tokens` too low
/// shows here. A fork's steps are not the agent's own.
fn cuts(store: &Store, since: i64) -> crate::log::Result<u32> {
    let n: i64 = store.db().query_row(
        "SELECT COUNT(*) FROM events
         WHERE kind = 'step_completed' AND ts > ?1 AND source NOT LIKE 'compaction:%'
           AND json_extract(payload, '$.output.stop_reason') = 'max_tokens'",
        [since],
        |r| r.get(0),
    )?;
    Ok(u32::try_from(count(n)).unwrap_or(u32::MAX))
}

pub(super) fn calls(db: &Connection, path: &str) -> rusqlite::Result<Vec<Call>> {
    let mut stmt = db.prepare(
        "SELECT started_at, step_id, model, upstream, status, refused, input_tokens, cache_read,
                cache_write, output_tokens, cost_micros, duration_ms
         FROM model_calls WHERE agent = ?1 ORDER BY started_at DESC, id DESC LIMIT ?2",
    )?;
    let n = |v: Option<i64>| v.map_or(0, count);
    let rows = stmt.query_map(params![path, CALLS], |r| {
        Ok(Call {
            started_at: Timestamp(r.get(0)?),
            step_id: Seq(count(r.get(1)?)),
            model: r.get(2)?,
            upstream: r.get(3)?,
            status: r.get::<_, Option<i64>>(4)?.and_then(|s| u16::try_from(s).ok()),
            refused: r.get(5)?,
            input_tokens: n(r.get(6)?),
            cache_read: n(r.get(7)?),
            cache_write: n(r.get(8)?),
            output_tokens: n(r.get(9)?),
            cost_micros: n(r.get(10)?),
            duration_ms: r.get::<_, Option<i64>>(11)?.map(count),
        })
    })?;
    rows.collect()
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
