//! The `tool_grants` rows (`fleetd/gateway.md`, "Tables"). The status of
//! a tool is [`crate::codemode::grants::status`], pure over [`rows`]; for
//! a caller's path it is [`status_for`] over [`lineage_rows`] (check 7).

use rusqlite::{Connection, params};

use super::{ToolGranted, ToolRevoked};
use crate::Timestamp;
use crate::children::{ChildPath, Kind};
use crate::codemode::grants::{GrantRow, GrantStatus, Pattern, Revoke, status};
use crate::fleet::{Actor, FleetError, FleetTx, Result};

/// Every grant row of `agent`, by pattern.
///
/// # Errors
///
/// SQLite failures; a stored pattern that does not parse.
pub fn rows(db: &Connection, agent: &str) -> Result<Vec<GrantRow>> {
    let mut stmt = db.prepare_cached(
        "SELECT pattern, granted_at, granted_by, revoked_at, revoked_by, reason
         FROM tool_grants WHERE agent = ?1 ORDER BY pattern",
    )?;
    let raw = stmt.query_map([agent], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<i64>>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in raw {
        let (pattern, granted_at, granted_by, revoked_at, revoked_by, reason) = row?;
        let pattern = Pattern::parse(&pattern)
            .map_err(|e| FleetError::Storage { detail: format!("tool_grants: {e}") })?;
        out.push(GrantRow {
            pattern,
            granted: granted_at.map(|at| (Timestamp(at), granted_by.unwrap_or_default())),
            revoked: revoked_at.map(|at| Revoke {
                at: Timestamp(at),
                by: revoked_by.unwrap_or_default(),
                reason: reason.unwrap_or_default(),
            }),
        });
    }
    Ok(out)
}

/// The rows of each agent whose grants a call of `path` needs (check 7,
/// A9): the caller and each ancestor, nearest first. A subsession
/// (`…/sub-<step_id>`) has no grants of its own: it uses its parent's.
///
/// # Errors
///
/// As [`rows`].
pub fn lineage_rows(db: &Connection, path: &str) -> Result<Vec<(String, Vec<GrantRow>)>> {
    let mut out = Vec::new();
    for agent in crate::proxy::lineage(path) {
        if ChildPath::parse(agent).is_ok_and(|p| p.kind() == Kind::Subsession) {
            continue;
        }
        out.push((agent.to_owned(), rows(db, agent)?));
    }
    Ok(out)
}

/// The rows a caller's call follows (check 7): for an agent's `path`, its
/// [`lineage_rows`]; for a run of `procedure` (`fleetd/procedures.md`,
/// "Model proxy and gateway"; K8), only `proc:<name>`'s rows: no agent's
/// grants apply to a run, whatever its path.
///
/// # Errors
///
/// As [`rows`].
pub fn of_caller(
    db: &Connection,
    path: &str,
    procedure: Option<&str>,
) -> Result<Vec<(String, Vec<GrantRow>)>> {
    match procedure {
        None => lineage_rows(db, path),
        Some(name) => {
            let grantee = proc_grantee(name);
            let own = rows(db, &grantee)?;
            Ok(vec![(grantee, own)])
        }
    }
}

/// The `tool_grants.agent` of procedure `name`'s grants: `proc:<name>`
/// (`daffy tools grant proc:<name> <pattern>`).
#[must_use]
pub fn proc_grantee(name: &str) -> String {
    format!("{PROC}{name}")
}

/// The prefix of a procedure's grantee ([`proc_grantee`]).
pub const PROC: &str = "proc:";

/// The agent whose grants a call of `path` follows (A9): its root, the
/// VM's agent. A child has the grants of its root, less its lineage's
/// revokes ([`status_for`]).
#[must_use]
pub fn grantee(path: &str) -> &str {
    crate::proxy::lineage(path).last().unwrap_or(path)
}

/// The status of `tool` for a caller with `lineage` ([`lineage_rows`],
/// nearest first, the root last): the nearest revoke, with that agent's
/// name; else the root's status. A child inherits its root's grants, and
/// a row of its own only narrows them: a grant the root lacks gives
/// nothing.
#[must_use]
pub fn status_for<'a>(
    lineage: &'a [(String, Vec<GrantRow>)],
    tool: &str,
) -> (&'a str, GrantStatus) {
    for (agent, rows) in lineage {
        if let s @ GrantStatus::Revoked(_) = status(rows, tool) {
            return (agent, s);
        }
    }
    match lineage.last() {
        Some((root, rows)) if status(rows, tool) == GrantStatus::NotGranted => {
            (root, GrantStatus::NotGranted)
        }
        Some(_) => (lineage[0].0.as_str(), GrantStatus::Granted),
        None => ("", GrantStatus::NotGranted),
    }
}

/// Grants `pattern` to `agent` by `actor`: sets `granted_*` and clears a
/// revoke, with a `tool_granted` row. `false`, and no write, when the row
/// grants it already.
///
/// # Errors
///
/// SQLite failures.
pub fn grant(tx: &mut FleetTx<'_>, agent: &str, pattern: &Pattern, actor: &Actor) -> Result<bool> {
    let rows = rows(tx.db(), agent)?;
    let row = rows.iter().find(|r| &r.pattern == pattern);
    if row.is_some_and(|r| r.granted.is_some() && r.revoked.is_none()) {
        return Ok(false);
    }
    tx.db().execute(
        "INSERT INTO tool_grants (agent, pattern, granted_at, granted_by) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(agent, pattern) DO UPDATE SET granted_at = excluded.granted_at,
           granted_by = excluded.granted_by, revoked_at = NULL, revoked_by = NULL, reason = NULL",
        params![agent, pattern.as_str(), tx.now().as_millis(), actor.to_string()],
    )?;
    tx.append(actor, Some(agent), &ToolGranted { pattern: pattern.to_string() })?;
    Ok(true)
}

/// Revokes `pattern` of `agent` by `actor` with `reason`, with a
/// `tool_revoked` row. A tool that only a `<backend>.*` row grants, or a
/// child's tool that it inherits, gets a row of its own with only
/// `revoked_*`. `false`, and no write, when `pattern` is revoked already
/// or not granted at all ([`status_for`]).
///
/// # Errors
///
/// SQLite failures.
pub fn revoke(
    tx: &mut FleetTx<'_>,
    agent: &str,
    pattern: &Pattern,
    actor: &Actor,
    reason: &str,
) -> Result<bool> {
    let has_row = rows(tx.db(), agent)?.iter().any(|r| &r.pattern == pattern);
    if status_for(&lineage_rows(tx.db(), agent)?, pattern.as_str()).1 != GrantStatus::Granted {
        return Ok(false);
    }
    let (now, by) = (tx.now().as_millis(), actor.to_string());
    if has_row {
        tx.db().execute(
            "UPDATE tool_grants SET revoked_at = ?3, revoked_by = ?4, reason = ?5
             WHERE agent = ?1 AND pattern = ?2",
            params![agent, pattern.as_str(), now, by, reason],
        )?;
    } else {
        tx.db().execute(
            "INSERT INTO tool_grants (agent, pattern, revoked_at, revoked_by, reason)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![agent, pattern.as_str(), now, by, reason],
        )?;
    }
    let revoked = ToolRevoked { pattern: pattern.to_string(), reason: reason.into() };
    tx.append(actor, Some(agent), &revoked)?;
    Ok(true)
}
