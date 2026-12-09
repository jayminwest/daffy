//! The `git_grants` rows: reads, and the grant and revoke of `daffy git`,
//! each with its `fleet_events` row in the same transaction.

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{Access, GitError, GitGranted, GitRevoked, GrantRow, Revoked};
use crate::Timestamp;
use crate::fleet::{Actor, FleetDb, FleetError, Result, supervision};
use crate::relay::is_repo;

const SELECT: &str = "SELECT agent, repo, access, granted_at, granted_by, revoked_at, \
                      revoked_by, reason FROM git_grants";

fn decode(r: &Row<'_>) -> rusqlite::Result<(GrantRow, String)> {
    let access: String = r.get(2)?;
    let revoked_at: Option<i64> = r.get(5)?;
    let row = GrantRow {
        agent: r.get(0)?,
        repo: r.get(1)?,
        access: Access::Read,
        granted_at: Timestamp(r.get(3)?),
        granted_by: r.get(4)?,
        revoked: match revoked_at {
            Some(at) => Some(Revoked {
                at: Timestamp(at),
                by: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                reason: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
            }),
            None => None,
        },
    };
    Ok((row, access))
}

fn rows_of(db: &Connection, sql: &str, args: impl rusqlite::Params) -> Result<Vec<GrantRow>> {
    let mut stmt = db.prepare_cached(sql)?;
    let raw = stmt.query_map(args, decode)?;
    let mut out = Vec::new();
    for one in raw {
        let (mut row, access) = one?;
        row.access = Access::parse(&access).ok_or_else(|| FleetError::Storage {
            detail: format!("git_grants: access {access:?} of {} {}", row.agent, row.repo),
        })?;
        out.push(row);
    }
    Ok(out)
}

/// Every row of `agent`, or of every agent, by agent and repo.
///
/// # Errors
///
/// SQLite failures; a stored access that is neither `read` nor `write`.
pub fn grants(db: &Connection, agent: Option<&str>) -> Result<Vec<GrantRow>> {
    match agent {
        Some(a) => rows_of(db, &format!("{SELECT} WHERE agent = ?1 ORDER BY repo"), [a]),
        None => rows_of(db, &format!("{SELECT} ORDER BY agent, repo"), params![]),
    }
}

/// The row of `agent` and `repo` (any case), if there is one.
///
/// # Errors
///
/// As [`grants`].
pub fn row(db: &Connection, agent: &str, repo: &str) -> Result<Option<GrantRow>> {
    let sql = format!("{SELECT} WHERE agent = ?1 AND repo = ?2");
    Ok(rows_of(db, &sql, params![agent, repo.to_ascii_lowercase()])?.pop())
}

/// `repo` checked and in lowercase.
fn repo_of(repo: &str) -> Result<String, GitError> {
    if is_repo(repo) {
        return Ok(repo.to_ascii_lowercase());
    }
    Err(GitError::Invalid {
        message: format!("{repo:?} is not <owner>/<repo>"),
        hint: "for example jayminwest/daffy, with no .git and no URL".into(),
    })
}

/// `agent` is a VM's agent in `agents`: a child uses its VM's grants.
fn known_agent(db: &Connection, agent: &str) -> Result<(), GitError> {
    let sql = "SELECT 1 FROM agents WHERE name = ?1 AND parent IS NULL";
    let found: Option<i64> = db.query_row(sql, [agent], |r| r.get(0)).optional()?;
    if found.is_some() {
        return Ok(());
    }
    Err(GitError::NoAgent { agent: agent.to_owned(), agents: supervision::agents(db)? })
}

/// Grants `repo` to `agent` with `access` by `actor`, with a `git_granted`
/// row: a new row, a new access, or a revoked row made live. `false`, and
/// no write, when the live row has that access already.
///
/// # Errors
///
/// [`GitError::NoAgent`], [`GitError::Invalid`] for a bad repo; SQLite
/// failures.
pub fn grant(
    db: &mut FleetDb,
    agent: &str,
    repo: &str,
    access: Access,
    actor: &Actor,
) -> Result<bool, GitError> {
    let repo = repo_of(repo)?;
    known_agent(db.db(), agent)?;
    let had = row(db.db(), agent, &repo)?;
    if had.is_some_and(|r| r.revoked.is_none() && r.access == access) {
        return Ok(false);
    }
    db.transaction(|tx| {
        tx.db().execute(
            "INSERT INTO git_grants (agent, repo, access, granted_at, granted_by)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(agent, repo) DO UPDATE SET access = excluded.access,
               granted_at = excluded.granted_at, granted_by = excluded.granted_by,
               revoked_at = NULL, revoked_by = NULL, reason = NULL",
            params![agent, repo, access.as_str(), tx.now().as_millis(), actor.to_string()],
        )?;
        let granted = GitGranted { agent: agent.to_owned(), repo: repo.clone(), access };
        tx.append(actor, Some(agent), &granted)?;
        Ok(())
    })?;
    Ok(true)
}

/// Revokes `agent`'s grant of `repo` by `actor` with `reason`, with a
/// `git_revoked` row. The next request of the agent's git is refused.
/// `false`, and no write, when there is no live grant.
///
/// # Errors
///
/// [`GitError::Invalid`] for a bad repo or an empty reason; SQLite
/// failures.
pub fn revoke(
    db: &mut FleetDb,
    agent: &str,
    repo: &str,
    actor: &Actor,
    reason: &str,
) -> Result<bool, GitError> {
    let repo = repo_of(repo)?;
    if reason.trim().is_empty() {
        let hint = "give --reason <text>".to_owned();
        return Err(GitError::Invalid { message: "a revoke needs a reason".into(), hint });
    }
    let Some(live) = row(db.db(), agent, &repo)?.filter(|r| r.revoked.is_none()) else {
        return Ok(false);
    };
    db.transaction(|tx| {
        tx.db().execute(
            "UPDATE git_grants SET revoked_at = ?3, revoked_by = ?4, reason = ?5
             WHERE agent = ?1 AND repo = ?2",
            params![agent, repo, tx.now().as_millis(), actor.to_string(), reason],
        )?;
        let revoked = GitRevoked {
            agent: agent.to_owned(),
            repo: repo.clone(),
            access: live.access,
            reason: reason.to_owned(),
        };
        tx.append(actor, Some(agent), &revoked)?;
        Ok(())
    })?;
    Ok(true)
}
