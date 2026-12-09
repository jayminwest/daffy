//! Checks 2-6 of `fleetd/model-proxy.md`, "Checks". Check 1 (the caller
//! and its `x-daffy-agent` path) is fleetd's header layer and the `agents`
//! table; the wait of check 4 is fleetd's: it calls [`replicated`] until
//! the replica has the step. "The agent" here is the caller's path.

use rusqlite::{Connection, OptionalExtension, params};

use super::calls::Call;
use super::{Body, Code, Refusal, calls};
use crate::children::Kind;
use crate::compaction::old_upstream;
use crate::definition::{self, Definition};
use crate::fleet::FleetDb;
use crate::log::payloads::{ModelInput, Prefix, StepKind};
use crate::log::{EventKind, read_on};
use crate::units::Usd;
use crate::{Hash, Seq, Timestamp};

/// Why a request does not go upstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// A check failed: 403 with `x-daffy-refused: 1`.
    Refused(Refusal),
    /// A DB or replica read failed: fleetd answers 503, and agentd retries
    /// as for fleetd unreachable.
    Failed(String),
    /// Check 4: the replica has the open model step, but no attempt of it
    /// with the body's hash. A rerun's new `step_started` may not have
    /// reached fleetd yet (its bytes can differ from attempt 1's), so fleetd
    /// waits as for the replica, then answers 503 as for [`Stop::Failed`].
    Pending(String),
}

impl From<rusqlite::Error> for Stop {
    fn from(e: rusqlite::Error) -> Self {
        Self::Failed(e.to_string())
    }
}

impl From<crate::log::LogError> for Stop {
    fn from(e: crate::log::LogError) -> Self {
        Self::Failed(e.to_string())
    }
}

/// A call that passed every check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The `step_started` of the call, in the replica.
    pub started: Seq,
    /// The definition label (`v4`) in effect at that step.
    pub definition: String,
}

fn refuse<T>(code: Code, text: impl std::fmt::Display) -> Result<T, Stop> {
    Err(Stop::Refused(Refusal::new(code, text)))
}

/// Checks 2 and 3: the kill switch is off and the operator has not held
/// `agent` (a caller's path) or any ancestor of it.
///
/// # Errors
///
/// [`Stop::Refused`] `kill_switch` or `agent_stopped`; [`Stop::Failed`].
pub fn gate(db: &Connection, agent: &str) -> Result<(), Stop> {
    kill_switch(db)?;
    held(db, agent)
}

/// Check 2 alone: a procedure run's gate (`fleetd/procedures.md`, "Model
/// proxy and gateway"). A run is cancelled, not held.
///
/// # Errors
///
/// [`Stop::Refused`] `kill_switch`; [`Stop::Failed`].
pub fn kill_switch(db: &Connection) -> Result<(), Stop> {
    let kill: i64 = db.query_row("SELECT kill_switch FROM fleet_state", [], |r| r.get(0))?;
    if kill != 0 {
        return refuse(
            Code::KillSwitch,
            "the fleet kill switch is on: no model call runs. Clear it with daffy fleet unkill",
        );
    }
    Ok(())
}

/// Check 3 of the proxy and check 5 of the gateway: `agent_stopped` when
/// the operator holds `path` or an ancestor of it (A13).
pub(crate) fn held(db: &Connection, path: &str) -> Result<(), Stop> {
    for agent in super::lineage(path) {
        let reason: Option<String> = db
            .query_row("SELECT reason FROM holds WHERE agent = ?1", [agent], |r| r.get(0))
            .optional()?;
        let Some(reason) = reason else { continue };
        let of = if agent == path { String::new() } else { format!(", an ancestor of {path}") };
        return refuse(
            Code::AgentStopped,
            format!(
                "the operator holds agent {agent}{of} ({reason}). Release it with daffy fleet release {agent}"
            ),
        );
    }
    Ok(())
}

/// The replica's `replicated_seq`: the wait of check 4 ends once it is at
/// least the request's `x-daffy-step`.
///
/// # Errors
///
/// SQLite failures; a replica with no `replica` row.
pub fn replicated(replica: &Connection) -> Result<Seq, Stop> {
    let n: i64 = replica.query_row("SELECT replicated_seq FROM replica", [], |r| r.get(0))?;
    Ok(Seq(u64::try_from(n).unwrap_or(0)))
}

/// Checks 4-6 for `call` (its path, its `x-daffy-step`, its run) with
/// `x-daffy-attempt` = `attempt` (`None`: an agentd that does not send it)
/// and body `bytes`, on its replica (`replica`) and `fleet.db` (`db`) at
/// `now`. Run it once [`replicated`] is at least the step.
///
/// # Errors
///
/// The first failed check's [`Stop::Refused`]; [`Stop::Failed`].
pub fn check(
    db: &Connection,
    replica: &Connection,
    call: &Call,
    attempt: Option<u32>,
    bytes: &[u8],
    now: Timestamp,
) -> Result<Checked, Stop> {
    let agent = call.path.as_str();
    let hash = Hash::of(bytes);
    let started = logged(replica, agent, Seq(call.step_id), attempt, &hash)?;
    let (label, def) = in_effect(replica, started)?;
    let head = head_prefix(replica, started)?;
    let body = Body::parse(bytes);
    definition_checks(&body, &label, &def, head.as_ref())?;
    match call.run {
        None => budgets(db, agent, &def, now)?,
        Some(run) => crate::fleet::procedures::budget::check(db, run, &def.model, now)?,
    }
    Ok(Checked { started, definition: label })
}

/// [`check`] of `call` (its path, its step) and, once it passes, the
/// call's row ([`calls::start`]), in one write transaction: of calls
/// checked at once, each sees the rows of the others in flight at
/// [`calls::IN_FLIGHT`], so a budget with room for one lets one through
/// (daffy-088544). Returns the row's id.
///
/// # Errors
///
/// The outer error: SQLite failures. The inner one: as [`check`]; then
/// nothing is written.
pub fn admit(
    db: &mut FleetDb,
    replica: &Connection,
    call: &Call,
    attempt: Option<u32>,
    bytes: &[u8],
) -> crate::fleet::Result<Result<i64, Stop>> {
    db.transaction(|tx| match check(tx.db(), replica, call, attempt, bytes, tx.now()) {
        Ok(_) => calls::start_in(tx, call).map(Ok),
        Err(why) => Ok(Err(why)),
    })
}

fn seq_param(s: Seq) -> i64 {
    i64::try_from(s.get()).unwrap_or(i64::MAX)
}

fn one(replica: &Connection, seq: i64) -> Result<Option<EventKind>, Stop> {
    Ok(read_on(replica, seq, seq)?.pop().map(|e| e.kind))
}

/// Check 4: the latest replicated `step_started` of model step `step` with
/// `request_hash` = `hash`, and no `step_completed` for it. With `attempt`,
/// only that attempt's `step_started` counts: another hash there is
/// `not_logged`, and none yet is [`Stop::Pending`] (a rerun on its way).
/// Without it, an open model step with only other hashes is
/// [`Stop::Pending`]: maybe a later attempt.
fn logged(
    replica: &Connection,
    agent: &str,
    step: Seq,
    attempt: Option<u32>,
    hash: &Hash,
) -> Result<Seq, Stop> {
    let upto = seq_param(replicated(replica)?);
    let id = seq_param(step);
    let completed: Option<i64> = replica
        .query_row(
            "SELECT seq FROM events WHERE kind = 'step_completed' AND step_id = ?1 AND seq <= ?2",
            params![id, upto],
            |r| r.get(0),
        )
        .optional()?;
    if completed.is_some() {
        return refuse(
            Code::NotLogged,
            format!(
                "step {step} of agent {agent} is already completed in its replica. agentd and fleetd disagree: report this as a bug"
            ),
        );
    }
    let mut stmt = replica.prepare_cached(
        "SELECT seq FROM events WHERE kind = 'step_started' AND step_id = ?1 AND seq <= ?2
         ORDER BY seq DESC",
    )?;
    let seqs: Vec<i64> =
        stmt.query_map(params![id, upto], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let mut open = false;
    for seq in seqs {
        let Some(EventKind::StepStarted(s)) = one(replica, seq)? else { continue };
        if s.kind != StepKind::Model {
            continue;
        }
        open = true;
        let input: Option<ModelInput> = serde_json::from_value(s.input).ok();
        let same = input.as_ref().is_some_and(|i| &i.request_hash == hash);
        match attempt {
            Some(n) if s.attempt == n && !same => {
                let logged = input.map_or_else(|| "none".into(), |i| i.request_hash.to_string());
                return refuse(
                    Code::NotLogged,
                    format!(
                        "attempt {n} of model step {step} of agent {agent} has request_hash {logged} in its replica, not {hash}. Only the body agentd logged goes upstream; if agentd sent it, report this as a bug"
                    ),
                );
            }
            Some(n) if s.attempt != n => {}
            _ if same => return Ok(Seq(u64::try_from(seq).unwrap_or(0))),
            _ => {}
        }
    }
    if open {
        let which = attempt.map_or_else(|| "no attempt".into(), |n| format!("no attempt {n}"));
        return Err(Stop::Pending(format!(
            "agent {agent}'s replica has {which} of model step {step} with request_hash {hash} (replicated to seq {upto}); a rerun's step_started may not have reached fleetd yet"
        )));
    }
    refuse(
        Code::NotLogged,
        format!(
            "agent {agent}'s replica has no model step {step} with request_hash {hash} (replicated to seq {upto}). Only a call that agentd logged goes upstream; if agentd sent it, report this as a bug"
        ),
    )
}

/// The definition in effect at `started`: the last `definition_loaded`
/// before it, with its label.
fn in_effect(replica: &Connection, started: Seq) -> Result<(String, Definition), Stop> {
    let at: Option<i64> = replica.query_row(
        "SELECT MAX(seq) FROM events WHERE kind = 'definition_loaded' AND seq < ?1",
        [seq_param(started)],
        |r| r.get(0),
    )?;
    let loaded = match at {
        Some(seq) => one(replica, seq)?,
        None => None,
    };
    let Some(EventKind::DefinitionLoaded(loaded)) = loaded else {
        return refuse(
            Code::Model,
            format!(
                "no definition_loaded before step {started} in the replica. Report this as a bug"
            ),
        );
    };
    let label = definition::number(&loaded.text).map_or(loaded.version, |n| format!("v{n}"));
    match definition::parse(&loaded.text) {
        Ok(def) => Ok((label, def)),
        Err(_) => refuse(
            Code::Model,
            format!(
                "definition {label} in effect at step {started} does not parse. Report this as a bug"
            ),
        ),
    }
}

/// The head's prefix at `started`: the fork of a model-switch compaction
/// runs on its model and upstream (R17).
fn head_prefix(replica: &Connection, started: Seq) -> Result<Option<Prefix>, Stop> {
    let at: Option<i64> = replica.query_row(
        "SELECT MAX(seq) FROM events WHERE kind = 'compaction_completed' AND seq < ?1",
        [seq_param(started)],
        |r| r.get(0),
    )?;
    let Some(seq) = at else { return Ok(None) };
    Ok(match one(replica, seq)? {
        Some(EventKind::CompactionCompleted(c)) => Some(c.prefix),
        _ => None,
    })
}

/// Check 5.
fn definition_checks(
    body: &Body,
    label: &str,
    def: &Definition,
    head: Option<&Prefix>,
) -> Result<(), Stop> {
    const BUG: &str = "agentd and fleetd disagree: report this as a bug";
    let model = body.model.as_deref();
    let head_model = head.map(|p| p.model.0.as_str());
    if model != Some(def.model.as_str()) && (model.is_none() || model != head_model) {
        let has = model.unwrap_or("no model");
        return refuse(
            Code::Model,
            format!("request has {has}, definition {label} has {}. {BUG}", def.model),
        );
    }
    let pin = body.provider.clone().unwrap_or_default();
    // The fork of a model switch pins the old model's upstream.
    let old = head.filter(|_| model != Some(def.model.as_str())).and_then(|h| old_upstream(def, h));
    let want = [old.unwrap_or_else(|| def.provider.upstream.clone())];
    if pin.order.as_deref() != Some(&want[..]) || pin.allow_fallbacks != Some(false) {
        return refuse(
            Code::Upstream,
            format!(
                "request has provider.order {:?} with allow_fallbacks {:?}, definition {label} pins [{:?}] with allow_fallbacks false. {BUG}",
                pin.order.unwrap_or_default(),
                pin.allow_fallbacks,
                want[0],
            ),
        );
    }
    if body.max_tokens.is_none_or(|m| m > u64::from(def.max_tokens)) {
        let has = body.max_tokens.map_or_else(|| "none".to_owned(), |m| m.to_string());
        return refuse(
            Code::MaxTokens,
            format!(
                "request has max_tokens {has}, definition {label} allows {}. {BUG}",
                def.max_tokens
            ),
        );
    }
    Ok(())
}

/// Check 6: the caller's budget, then each ancestor's (its latest saved
/// definition's), then the fleet's. Each sum holds the descendants' calls.
/// A `budget` refusal names the path that refused ([`Refusal::budget`]).
fn budgets(db: &Connection, agent: &str, def: &Definition, now: Timestamp) -> Result<(), Stop> {
    let sub = Kind::of(agent) == Kind::Subsession;
    let own = std::iter::once((agent, Some(def.limits.clone())));
    let ancestors = super::lineage(agent).skip(1).map(|a| (a, calls::limits(db, a)));
    for (who, limits) in own.chain(ancestors) {
        let Some(limits) = limits else { continue };
        let Some(cap) = limits.daily_cost else { continue };
        let spent = calls::spent(db, Some(who), now)?;
        if spent >= cap.0 {
            let (resume, auto) = resume_text(&limits.budget_resume, sub);
            let of =
                if who == agent { String::new() } else { format!(", an ancestor of {agent},") };
            let text = format!(
                "agent {who}{of} spent ${} in the last 24 h. limits.daily_cost is ${cap}. Raise it with daffy def push, {resume}. limits.budget_resume = \"{}\".",
                Usd(spent),
                limits.budget_resume,
            );
            return Err(budget(Code::Budget, text, auto, Some(who)));
        }
    }
    let (then, auto) = resume_text(&def.limits.budget_resume, sub);
    if let Some(cap) = calls::fleet_budget(db)? {
        let spent = calls::spent(db, None, now)?;
        if spent >= cap.0 {
            let text = format!(
                "the fleet spent ${} in the last 24 h. The fleet budget is ${cap}. Raise it with daffy fleet budget <usd> or turn it off with daffy fleet budget --off, {then}. limits.budget_resume = \"{}\".",
                Usd(spent),
                def.limits.budget_resume,
            );
            return Err(budget(Code::FleetBudget, text, auto, None));
        }
    }
    Ok(())
}

/// What follows a budget raise in the refusal, and whether fleetd resumes.
/// fleetd never resumes a subsession (`sub`): it has no command long-poll.
fn resume_text(resume: &str, sub: bool) -> (&'static str, bool) {
    if sub {
        (
            "then its parent ends it with end_child and spawns it again: fleetd resumes no subsession",
            false,
        )
    } else if resume == "auto" {
        ("fleetd resumes the agent when the budget has room", true)
    } else {
        ("then daffy resume", false)
    }
}

fn budget(code: Code, text: String, auto: bool, who: Option<&str>) -> Stop {
    let mut r = Refusal::new(code, text);
    r.auto_resume = auto;
    r.budget = who.map(str::to_owned);
    Stop::Refused(r)
}
