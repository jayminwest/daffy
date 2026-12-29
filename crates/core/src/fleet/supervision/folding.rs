//! Alerts that fold into an ancestor's (`fleetd/supervision.md`, "Alerts to
//! the operator"; daffy-aaf7d5): one cap, one alert.
//!
//! An agent's `limits.daily_cost` covers its descendants' calls
//! (`fleetd/model-proxy.md`, "Budgets"), so a cap it hits refuses each of
//! them too, and each refusal raised its own `budget` alert about the
//! caller's path within seconds of the others: one cap, many pushes.
//!
//! - [`ancestor_cap`]: the path whose cap refused a caller, when it is an
//!   ancestor's. The alert row is about that path, so `alert_quiet` and the
//!   dashboard fold its descendants' rows into it.
//! - [`folded`]: whether an alert about a descendant path folds into an
//!   ancestor's open or recent alert of the same code, which the pusher
//!   asks.
//! - [`topmost`]: the same over the open alerts a page shows, which the
//!   dashboard folds by.
//!
//! A path is its parts joined by `/` (`core/children.md`, "Attribution"),
//! so `pm-2` is no ancestor of `pm`.

use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

use crate::Timestamp;
use crate::fleet::Result;
use crate::proxy::lineage;

/// The codes that fold: the budget refusals of one cap. Any other alert of
/// a descendant path is its own.
pub const CODES: [&str; 2] = ["budget", "fleet_budget"];

/// Whether `code` folds into an ancestor's alert of the same code.
#[must_use]
pub fn folds(code: &str) -> bool {
    CODES.contains(&code)
}

/// `path`'s ancestors, nearest first: `pm/lead/sub-7`, `pm/lead`, `pm`.
/// None for an agent name (`pm`).
pub fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    lineage(path).skip(1)
}

/// The path whose cap refused `caller`, when it is one of its ancestors:
/// `budget` is the path whose `limits.daily_cost` refused
/// (`Refusal::budget`). The refusal's alert is that path's, so one cap that
/// refuses many descendants is one alert (daffy-aaf7d5). `None` for the
/// caller's own cap, an unrelated path, or the fleet budget.
#[must_use]
pub fn ancestor_cap<'a>(caller: &str, budget: Option<&'a str>) -> Option<&'a str> {
    let who = budget?;
    ancestors(caller).any(|a| a == who).then_some(who)
}

/// The topmost ancestor of `path` for which `has` is true: a descendant's
/// alert folds into the highest ancestor's alert of the same code that is
/// already open, so `pm/lead/sub-7` folds into `pm`'s fold, not its
/// parent's, when both are open.
#[must_use]
pub fn topmost(path: &str, has: impl Fn(&str) -> bool) -> Option<&str> {
    ancestors(path).filter(|a| has(*a)).last()
}

/// Whether an alert about `agent` with `code` folds into an ancestor's open
/// (no ack) or within-`quiet`-pushed alert of the same code: the operator
/// has the ancestor's alert, and this one repeats it (daffy-aaf7d5).
/// `false` for a code that does not fold, and for a path with no such
/// ancestor: a subagent's own smaller cap surfaces as its own alert.
///
/// # Errors
///
/// SQLite failures.
pub fn folded(
    db: &Connection,
    agent: &str,
    code: &str,
    quiet: Duration,
    now: Timestamp,
) -> Result<bool> {
    if !folds(code) {
        return Ok(false);
    }
    for ancestor in ancestors(agent) {
        if active(db, ancestor, code, quiet, now)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `agent` has an open `code` alert (no ack) or one pushed within
/// `quiet`.
fn active(
    db: &Connection,
    agent: &str,
    code: &str,
    quiet: Duration,
    now: Timestamp,
) -> Result<bool> {
    let open: Option<i64> = db
        .query_row(
            "SELECT 1 FROM fleet_events e WHERE e.kind = 'alert' AND e.agent = ?1
             AND json_extract(e.payload, '$.code') = ?2
             AND NOT EXISTS (SELECT 1 FROM alert_acks a WHERE a.alert_seq = e.seq)
             LIMIT 1",
            params![agent, code],
            |r| r.get(0),
        )
        .optional()?;
    if open.is_some() {
        return Ok(true);
    }
    let pushed: Option<i64> = db
        .query_row(
            "SELECT ts FROM alert_pushes WHERE agent = ?1 AND code = ?2",
            params![agent, code],
            |r| r.get(0),
        )
        .optional()?;
    Ok(pushed.is_some_and(|at| now.as_millis() - at < ms(quiet)))
}

fn ms(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}
