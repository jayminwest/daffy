//! The event triggers of procedures and notify (`fleetd/procedures.md`,
//! "Triggers", "Trigger URL", "Notify"), one feature:
//!
//! - Public port: `POST /proc/<name>`, the trigger URL ([`url`]).
//! - Socket ops: `proc_token_add`, `proc_token_ls`, `proc_token_rm`.
//! - A task, the fleet events follower ([`follow`]): each `fleet_events`
//!   row starts the procedures whose `trigger.fleet` it matches, and a
//!   `run_ended` row notifies the run's targets.
//!
//! The Slack trigger is in the `slack` feature's event request ([`slack`]),
//! so it queues in the transaction of the event's `slack_seen` row. The
//! rules are `daffy_core::fleet::procedures::{triggers, hook, notify,
//! follow}`; runs queue through the one trigger check, `queue`.

mod follow;
mod url;

use std::sync::Arc;

use daffy_core::control::ErrorBody;
use daffy_core::fleet::procedures::hook;
use daffy_core::fleet::procedures::triggers::{self, Queue};
use daffy_core::fleet::procedures::{self as procs, ProcedureError};
use daffy_core::fleet::{Actor, FleetError, FleetTx};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::fleet::error_body;
use crate::{Feature, Fleet, Parts, blocking, no_recover};

pub const FEATURE: Feature = Feature { schema: triggers::SCHEMA, recover: no_recover, mount };

fn mount(fleet: &Fleet) -> Parts {
    let hook = Arc::new(url::Hook::new(fleet));
    let op = |f: fn(&Fleet, Value) -> Result<Value, ErrorBody>| {
        let fleet = fleet.clone();
        move |v: Value| {
            let fleet = fleet.clone();
            async move { blocking(move || f(&fleet, v)).await }
        }
    };
    Parts::new()
        .public(url::routes(hook))
        .op("proc_token_add", op(token_add))
        .op("proc_token_ls", op(token_ls))
        .op("proc_token_rm", op(token_rm))
        .task(follow::run(fleet.clone()))
}

/// An answer body of a procedures error.
fn body(e: &ProcedureError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint())
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

#[derive(Deserialize)]
struct Prefix {
    name: String,
    prefix: String,
}

fn args<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, ErrorBody> {
    serde_json::from_value(v).map_err(|e| {
        let hint = Some("see 'daffy proc token --help'".into());
        ErrorBody::new("invalid", format!("bad request: {e}"), hint)
    })
}

/// `f` on the writer; its procedures error as the answer.
fn write<T>(
    fleet: &Fleet,
    f: impl FnOnce(&mut daffy_core::fleet::FleetDb) -> Result<T, ProcedureError>,
) -> Result<T, ErrorBody> {
    fleet.write(|db| Ok(f(db))).map_err(|e| error_body(&e))?.map_err(|e| body(&e))
}

/// `daffy proc token add`: a new token of 32 random bytes, shown once.
fn token_add(fleet: &Fleet, v: Value) -> Result<Value, ErrorBody> {
    let a: Name = args(v)?;
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| ErrorBody::new("internal", "the system's random source failed", None))?;
    let max = fleet.settings().proc.max_tokens;
    let t = write(fleet, |db| hook::add_token(db, &a.name, &Actor::Operator, &bytes, max))?;
    Ok(json!(t))
}

/// `daffy proc token ls`.
fn token_ls(fleet: &Fleet, v: Value) -> Result<Value, ErrorBody> {
    let a: Name = args(v)?;
    let db = fleet.reader().map_err(|e| error_body(&e))?;
    let tokens = hook::tokens(db.db(), &a.name).map_err(|e| body(&e))?;
    Ok(json!({ "procedure": a.name, "tokens": tokens }))
}

/// `daffy proc token rm`.
fn token_rm(fleet: &Fleet, v: Value) -> Result<Value, ErrorBody> {
    let a: Prefix = args(v)?;
    write(fleet, |db| hook::revoke_token(db, &a.name, &a.prefix, &Actor::Operator))?;
    Ok(json!({ "procedure": a.name, "prefix": a.prefix }))
}

/// The Slack trigger, in the transaction that inserted the event's
/// `slack_seen` row: a run of each procedure whose `trigger.slack` matches
/// `event`, which `agent`'s app (bot `bot`) got. Whether it queued one;
/// the caller wakes the dispatch ([`queued`]) after the commit. With
/// procedures off, nothing.
///
/// # Errors
///
/// A failed write: the event is not taken, and Slack retries it.
pub(crate) fn slack(
    fleet: &Fleet,
    tx: &mut FleetTx<'_>,
    (agent, bot): (&str, &str),
    event: &Value,
) -> Result<bool, FleetError> {
    let s = fleet.settings();
    if !s.proc.enable {
        return Ok(false);
    }
    let q = Queue { max_depth: s.proc.max_depth, quiet: s.alert_quiet };
    let seed = &mut crate::features::proc_runner::seed;
    match procs::triggers::slack(tx, (agent, bot), event, q, seed) {
        Ok(done) => Ok(!done.runs.is_empty()),
        Err(ProcedureError::Fleet(e)) => Err(e),
        Err(e) => Err(FleetError::Storage { detail: e.to_string() }),
    }
}

/// After a transaction that queued runs: wakes the dispatch.
pub(crate) fn queued(fleet: &Fleet) {
    crate::features::proc_runner::wake(fleet);
}
