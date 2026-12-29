//! The `model_calls` rows, the budget sums, the fleet budget and the
//! budget waits of `limits.budget_resume = "auto"`
//! (`fleetd/model-proxy.md`, "Calls table" and "Budgets").
//!
//! Every request that reaches check 2 gets exactly one row (invariant 4):
//! [`refused`] for a refusal or a replica wait that timed out, [`start`]
//! then [`finish`] for a forwarded call. A row's `agent` is the caller's
//! path (M7); the sums of a path hold its descendants' rows (A10).

use std::path::Path;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use super::{Code, DAY_MS, Meter, Refusal, micros};
use crate::children::ChildPath;
use crate::definition::Limits;
use crate::fleet::definitions;
use crate::fleet::{Actor, Alert, FleetDb, FleetKind, FleetTx, Result, supervision};
use crate::procedure::journal::RunId;
use crate::replica;
use crate::units::Usd;
use crate::{Hash, Timestamp};

/// The request half of a row: what fleetd knows when the checks finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    /// The caller's path (`x-daffy-agent`), the row's `agent`: the VM's
    /// agent or a descendant of it, or a run's path. A budget refusal's
    /// alert and wait are its.
    pub path: String,
    /// `x-daffy-step`; 0 when the header is missing.
    pub step_id: u64,
    pub started_at: Timestamp,
    /// The body's `model`, or empty.
    pub model: String,
    /// The body's `provider.order[0]`, the upstream the call is pinned to
    /// (`fleetd/model-proxy.md`, check 5); `None` when the body has none.
    /// A failed call's outage is this upstream's (`provider_down`).
    pub pinned: Option<String>,
    pub request_hash: Hash,
    pub bytes: u64,
    /// The procedure run of an agent call's path (`run-<id>/c<n>-<k>`, or
    /// `run-<id>/e<epoch>-c<n>-<k>` from epoch 2): its budgets are the run's, none of an agent's (`fleetd/procedures.md`,
    /// "Budgets"). `None` for an agent's call.
    pub run: Option<RunId>,
}

fn i64_of(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn insert(tx: &FleetTx<'_>, call: &Call) -> Result<i64> {
    tx.db().execute(
        "INSERT INTO model_calls (agent, step_id, started_at, model, pinned, request_hash, bytes)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            call.path,
            i64_of(call.step_id),
            call.started_at.as_millis(),
            call.model,
            call.pinned,
            call.request_hash.as_str(),
            i64_of(call.bytes),
        ],
    )?;
    Ok(tx.db().last_insert_rowid())
}

fn duration(call: &Call, now: Timestamp) -> i64 {
    (now.as_millis() - call.started_at.as_millis()).max(0)
}

/// The row of a forwarded call, before the first byte goes upstream. A
/// forwarded call also ends its path's budget wait: it has room. fleetd
/// writes it in the transaction of its checks, [`super::admit`].
///
/// # Errors
///
/// SQLite failures.
pub fn start(db: &mut FleetDb, call: &Call) -> Result<i64> {
    db.transaction(|tx| start_in(tx, call))
}

/// [`start`] in the transaction `tx`.
pub(super) fn start_in(tx: &FleetTx<'_>, call: &Call) -> Result<i64> {
    tx.db().execute("DELETE FROM budget_waits WHERE agent = ?1", [call.path.as_str()])?;
    insert(tx, call)
}

/// The row of a call that does not go upstream: `status` 403 with the
/// refusal, or 503 with `refusal` `None` (the replica wait timed out). A
/// budget refusal also appends its `alert` about the path whose cap refused
/// (the caller's, or an ancestor's: one cap, one alert; daffy-aaf7d5) and,
/// with `auto_resume`, the caller's budget wait (`fleetd/model-proxy.md`,
/// "Budget waits").
///
/// # Errors
///
/// SQLite failures.
pub fn refused(
    db: &mut FleetDb,
    call: &Call,
    status: u16,
    refusal: Option<&Refusal>,
) -> Result<i64> {
    db.transaction(|tx| {
        let id = insert(tx, call)?;
        let code = refusal.map(|r| r.code.as_str());
        tx.db().execute(
            "UPDATE model_calls SET status = ?2, refused = ?3, duration_ms = ?4 WHERE id = ?1",
            params![id, status, code, duration(call, tx.now())],
        )?;
        if let Some(r) = refusal.filter(|r| r.code.is_budget()) {
            // The alert is the refusing cap's: an ancestor's cap that refuses
            // its descendants is one alert, not one per path (daffy-aaf7d5).
            let who = supervision::folding::ancestor_cap(&call.path, r.budget.as_deref())
                .unwrap_or(call.path.as_str());
            let alert = Alert { code: r.code.as_str().into(), text: r.message.clone(), seq: None };
            tx.append(&Actor::Fleetd, Some(who), &alert)?;
            if r.auto_resume {
                tx.db().execute(
                    "INSERT INTO budget_waits (agent, code, refused_at, budget)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(agent) DO UPDATE SET code = excluded.code,
                       refused_at = excluded.refused_at, budget = excluded.budget",
                    params![call.path, r.code.as_str(), tx.now().as_millis(), r.budget],
                )?;
            }
        }
        Ok(id)
    })
}

/// How a forwarded call ended.
#[derive(Debug, Clone, PartialEq)]
pub struct End {
    pub duration_ms: u64,
    /// The status agentd got; `None` when the stream broke.
    pub status: Option<u16>,
    pub meter: Meter,
}

/// Updates row `id` once its stream ended. A call whose stream broke
/// counts with the cost `OpenRouter` reported so far, or 0. A stream
/// `error` event writes the attempt's `upstream_error`; a good call leaves
/// it NULL. The end also opens, refreshes or ends its upstream's outage
/// ([`super::provider_down`], O26), in the same transaction.
///
/// # Errors
///
/// SQLite failures.
pub fn finish(db: &mut FleetDb, id: i64, end: &End) -> Result<()> {
    let m = &end.meter;
    let u = &m.usage;
    let tokens = |n: u64| m.has_usage.then(|| i64_of(n));
    db.transaction(|tx| {
        tx.db().execute(
            "UPDATE model_calls SET duration_ms = ?2, status = ?3, upstream = ?4,
               upstream_error = ?5, message_id = ?6, input_tokens = ?7, output_tokens = ?8,
               cache_read = ?9, cache_write = ?10, cost_micros = ?11
             WHERE id = ?1",
            params![
                id,
                i64_of(end.duration_ms),
                end.status,
                m.upstream,
                m.error,
                m.id,
                tokens(u.input_tokens),
                tokens(u.output_tokens),
                tokens(u.cache_read_tokens),
                tokens(u.cache_write_tokens),
                micros(u.cost.unwrap_or(0.0)),
            ],
        )?;
        super::provider_down::note(tx, id, end)
    })
}

/// Start step 3: closes the rows of calls that a crash cut, with `status`
/// NULL and `duration_ms` 0.
///
/// # Errors
///
/// SQLite failures.
pub fn recover(db: &mut FleetDb) -> Result<()> {
    db.transaction(|tx| {
        tx.db().execute(
            "UPDATE model_calls SET duration_ms = 0, status = NULL WHERE duration_ms IS NULL",
            [],
        )?;
        Ok(())
    })
}

/// The rows of `?2` and of its descendants (`<path>/…`), or every row
/// for NULL: the roll-up of `fleetd/model-proxy.md`, "Budgets".
///
/// The descendants are the half-open range `[?2 || '/', ?2 || '0')` (`'0'`
/// is the byte after `'/'`), which holds exactly the rows whose `agent`
/// starts with `?2 || '/'` and lets SQLite read them from
/// `model_calls_agent_time` (daffy-b3ed7b); a `substr()` match scans.
const OF: &str = "(?2 IS NULL OR agent = ?2 OR (agent >= ?2 || '/' AND agent < ?2 || '0'))";

/// What a call in flight counts against the budgets until [`finish`]
/// writes its cost (daffy-088544): its row has no `duration_ms` yet. Of
/// calls checked at once, each sees the others in flight, so a budget with
/// room for one call does not let the rest go upstream too. A refused row,
/// a finished one and one that [`recover`] closed count their cost.
pub const IN_FLIGHT: Usd = Usd(100_000);

/// A row's cost in micros for the sums; `?3` is [`IN_FLIGHT`].
const COST: &str = "COALESCE(cost_micros, CASE WHEN duration_ms IS NULL THEN ?3 ELSE 0 END)";

/// Cost in micros of the calls that started in the 24 h before `now`: of
/// `agent` (a path) and its descendants, or of the whole fleet for `None`.
/// A call in flight counts [`IN_FLIGHT`].
///
/// # Errors
///
/// SQLite failures.
pub fn spent(db: &Connection, agent: Option<&str>, now: Timestamp) -> rusqlite::Result<u64> {
    spent_after(db, agent, now.as_millis() - DAY_MS, IN_FLIGHT)
}

/// Cost in micros of the calls that started after `since` (ms), of
/// `agent` and its descendants or of the fleet, a call in flight at
/// `reserve`: [`spent`] with `i64::MIN` for all time (a procedure run's
/// cost, `fleetd/procedures.md`, "Budgets").
///
/// # Errors
///
/// SQLite failures.
pub fn spent_after(
    db: &Connection,
    agent: Option<&str>,
    since: i64,
    reserve: Usd,
) -> rusqlite::Result<u64> {
    let sum: i64 = db.query_row(
        &format!("SELECT COALESCE(SUM({COST}), 0) FROM model_calls WHERE started_at > ?1 AND {OF}"),
        params![since, agent, i64_of(reserve.0)],
        |r| r.get(0),
    )?;
    Ok(u64::try_from(sum).unwrap_or(0))
}

/// The earliest time from `now` on at which the 24 h sum (of `agent`, or
/// the fleet) is under `cap`: when enough of the oldest calls have left
/// the window. `now` when it is under already. A call in flight counts
/// [`IN_FLIGHT`] until it finishes.
///
/// # Errors
///
/// SQLite failures.
pub fn room_at(
    db: &Connection,
    agent: Option<&str>,
    cap: u64,
    now: Timestamp,
) -> rusqlite::Result<Timestamp> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT started_at, {COST} FROM model_calls
         WHERE started_at > ?1 AND {OF} ORDER BY started_at"
    ))?;
    let (since, reserve) = (now.as_millis() - DAY_MS, i64_of(IN_FLIGHT.0));
    let rows: Vec<(i64, i64)> = stmt
        .query_map(params![since, agent, reserve], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut sum: u64 = rows.iter().map(|(_, c)| u64::try_from(*c).unwrap_or(0)).sum();
    let mut at = now;
    for (started, cost) in rows {
        if sum < cap {
            break;
        }
        sum = sum.saturating_sub(u64::try_from(cost).unwrap_or(0));
        at = Timestamp(started + DAY_MS);
    }
    Ok(at)
}

/// The fleet budget, `None` when off.
///
/// # Errors
///
/// SQLite failures.
pub fn fleet_budget(db: &Connection) -> rusqlite::Result<Option<Usd>> {
    let micros: Option<i64> =
        db.query_row("SELECT fleet_budget FROM fleet_state", [], |r| r.get(0))?;
    Ok(micros.map(|m| Usd(u64::try_from(m).unwrap_or(0))))
}

/// Kind `fleet_budget_set`: the operator changed the fleet budget. USD as
/// `"12.50"`; `None` is off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetBudgetSet {
    pub old: Option<String>,
    pub new: Option<String>,
}

impl FleetKind for FleetBudgetSet {
    const KIND: &'static str = "fleet_budget_set";
    const V: u32 = 1;
}

/// Sets the fleet budget (`daffy fleet budget`, or the dashboard's form)
/// by `by`, its event first in the same transaction (supervision
/// invariant 1). A budget equal to the old one changes nothing and appends
/// nothing.
///
/// # Errors
///
/// SQLite failures.
pub fn set_fleet_budget(db: &mut FleetDb, by: &Actor, new: Option<Usd>) -> Result<FleetBudgetSet> {
    db.transaction(|tx| {
        let old = fleet_budget(tx.db())?;
        let set =
            FleetBudgetSet { old: old.map(|u| u.to_string()), new: new.map(|u| u.to_string()) };
        if old != new {
            tx.append(by, None, &set)?;
            let micros = new.map(|u| i64_of(u.0));
            tx.db().execute("UPDATE fleet_state SET fleet_budget = ?1", [micros])?;
        }
        Ok(set)
    })
}

/// The reason of the `resume` that a budget wait queues.
pub const ROOM: &str = "budget has room";

/// One budget wait: the path that waits, the refusal code, and the path
/// whose `limits.daily_cost` refused (`None` for the fleet budget).
struct Wait {
    agent: String,
    code: String,
    budget: Option<String>,
}

impl Wait {
    fn of(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self { agent: r.get(0)?, code: r.get(1)?, budget: r.get(2)? })
    }
}

/// Queues a `resume` for each path whose budget wait has room at `now`,
/// and ends its wait: the `commands` row and its `command_queued` in one
/// transaction per path (`fleetd/model-proxy.md`, "Budget waits"). A path
/// that the operator holds, or an ancestor of it, keeps its wait until
/// the release; so does a path that its own replica, or an ancestor's,
/// projects as paused (daffy-15f2b1). `data` is fleetd's data directory,
/// where the replicas live. Returns the resumed paths.
///
/// # Errors
///
/// SQLite failures.
pub fn resume_due(db: &mut FleetDb, now: Timestamp, data: &Path) -> Result<Vec<String>> {
    let waits: Vec<Wait> = {
        let mut stmt =
            db.db().prepare("SELECT agent, code, budget FROM budget_waits ORDER BY agent")?;
        stmt.query_map([], Wait::of)?.collect::<rusqlite::Result<_>>()?
    };
    let mut resumed = Vec::new();
    for wait in waits {
        if super::held(db.db(), &wait.agent).is_err()
            || !has_room(db.db(), &wait, now)?
            || paused(data, &wait.agent)
        {
            continue;
        }
        let agent = wait.agent;
        db.transaction(|tx| {
            tx.db().execute("DELETE FROM budget_waits WHERE agent = ?1", [&agent])?;
            supervision::queue(tx, &agent, supervision::RESUME, ROOM).map(drop)
        })?;
        resumed.push(agent);
    }
    Ok(resumed)
}

/// Whether `path` or an ancestor of it projects a pause in its replica:
/// the last `agent_paused` with no later `agent_resumed`, which is the
/// projection behind the `paused` status (`fleetd/supervision.md`, "Agent
/// status"). A pause is not fleetd's to undo, and a subagent woken while
/// its parent is paused runs with no parent, so a paused path keeps its
/// wait.
///
/// A path with no replica, or with one fleetd cannot read, has no known
/// pause: it counts as running, as does a pause the replica has not
/// replicated yet. A `resume` of fleetd's clears only a pause by `Fleetd`
/// (`fleetd/supervision.md`, "Commands to agentd"), so one that fleetd
/// queues for an operator's pause changes nothing.
fn paused(data: &Path, path: &str) -> bool {
    super::lineage(path).any(|agent| {
        supervision::status::replica_view(&replica::file(data, agent)).is_ok_and(|v| v.paused)
    })
}

/// Whether the budget that refused `wait` has room at `now`. The cap is
/// the one in effect now: the latest `limits.daily_cost` of the path that
/// refused (a wait from before migration 2 names none: its own), or the
/// fleet budget. A cap that was turned off is room.
fn has_room(db: &Connection, wait: &Wait, now: Timestamp) -> rusqlite::Result<bool> {
    let fleet = wait.code == Code::FleetBudget.as_str();
    let who = wait.budget.as_deref().unwrap_or(&wait.agent);
    let cap = if fleet { fleet_budget(db)? } else { daily_cost(db, who) };
    Ok(match cap {
        None => true,
        Some(cap) => room_at(db, (!fleet).then_some(who), cap.0, now)? <= now,
    })
}

/// The latest saved `limits.daily_cost` of an agent or of a subagent's
/// path; `None` when it has none or its text does not parse.
#[must_use]
pub fn daily_cost(db: &Connection, agent: &str) -> Option<Usd> {
    limits(db, agent)?.daily_cost
}

/// The `[limits]` of the latest saved definition of an agent or of a
/// subagent's path; `None` when it has none (a subsession runs on its
/// parent's) or its text does not parse.
#[must_use]
pub fn limits(db: &Connection, agent: &str) -> Option<Limits> {
    let path = ChildPath::parse(agent).ok()?;
    let latest = definitions::latest(db, path).ok()?;
    Some(crate::definition::parse(&latest.text).ok()?.limits)
}
