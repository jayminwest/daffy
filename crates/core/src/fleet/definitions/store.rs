//! The reads and the one write transaction of `definition_versions`.
//!
//! Each function takes whose definition it is as a [`ChildPath`]: an
//! agent's name, or a subagent's `<agent>/<name>` (M7). A subsession has no
//! definition of its own.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{DefError, DefinitionSaved, REVERT, Saved, Version, VersionMeta, check, stamp};
use crate::Timestamp;
use crate::children::{ChildPath, Kind, subset};
use crate::definition::{self, Definition, FieldError};
use crate::fleet::{Actor, AgentName, FleetDb, FleetError, FleetTx};
use crate::procedure::attribution::is_run_name;
use crate::replica;

type Result<T> = std::result::Result<T, DefError>;

const SELECT: &str =
    "SELECT agent, version, sha256, saved_at, saved_by, comment, text FROM definition_versions";

fn decode(r: &Row<'_>) -> rusqlite::Result<Version> {
    let bad = |i, e: &dyn std::fmt::Display| {
        rusqlite::Error::FromSqlConversionFailure(
            i,
            rusqlite::types::Type::Text,
            e.to_string().into(),
        )
    };
    let agent: String = r.get(0)?;
    let sha: String = r.get(2)?;
    let version: i64 = r.get(1)?;
    Ok(Version {
        meta: VersionMeta {
            agent: ChildPath::parse(&agent).map_err(|e| bad(0, &e))?,
            version: u64::try_from(version).map_err(|e| bad(1, &e))?,
            sha256: sha.parse().map_err(|e| bad(2, &e))?,
            saved_at: Timestamp(r.get(3)?),
            saved_by: r.get(4)?,
            comment: r.get(5)?,
        },
        text: r.get(6)?,
    })
}

fn n(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// Whether `agent` is in `agents`.
///
/// # Errors
///
/// SQLite failures.
pub fn is_agent(db: &Connection, agent: &AgentName) -> Result<bool> {
    exists(db, agent.as_str())
}

fn exists(db: &Connection, name: &str) -> Result<bool> {
    let found: Option<i64> =
        db.query_row("SELECT 1 FROM agents WHERE name = ?1", [name], |r| r.get(0)).optional()?;
    Ok(found.is_some())
}

fn known(db: &Connection, agent: &ChildPath) -> Result<()> {
    if exists(db, &agent.to_string())? {
        Ok(())
    } else {
        Err(DefError::NoAgent { agent: agent.clone() })
    }
}

/// The path of a definition: an agent or a subagent, not a subsession.
fn owner(agent: impl Into<ChildPath>) -> Result<ChildPath> {
    let agent = agent.into();
    if agent.kind() == Kind::Subsession {
        return Err(DefError::Invalid {
            errors: vec![FieldError::new(
                "name",
                Some(&toml::Value::String(agent.to_string())),
                "is a subsession's path: a subsession runs on its parent's definition",
                Some("an agent's name, or a subagent's \"<agent>/<name>\"".into()),
            )],
        });
    }
    Ok(agent)
}

/// The agent's newest version.
///
/// # Errors
///
/// [`DefError::NoAgent`]; SQLite failures.
pub fn latest(db: &Connection, agent: impl Into<ChildPath>) -> Result<Version> {
    let agent = owner(agent)?;
    known(db, &agent)?;
    let sql = format!("{SELECT} WHERE agent = ?1 ORDER BY version DESC LIMIT 1");
    let row = db.query_row(&sql, [agent.to_string()], decode).optional()?;
    row.ok_or(DefError::NoVersion { agent, version: 1 })
}

/// Version `version` of the agent.
///
/// # Errors
///
/// [`DefError::NoAgent`], [`DefError::NoVersion`]; SQLite failures.
pub fn get(db: &Connection, agent: impl Into<ChildPath>, version: u64) -> Result<Version> {
    let agent = owner(agent)?;
    known(db, &agent)?;
    let sql = format!("{SELECT} WHERE agent = ?1 AND version = ?2");
    let row = db.query_row(&sql, params![agent.to_string(), n(version)], decode).optional()?;
    row.ok_or(DefError::NoVersion { agent, version })
}

/// Every version of the agent, oldest first.
///
/// # Errors
///
/// [`DefError::NoAgent`]; SQLite failures.
pub fn list(db: &Connection, agent: impl Into<ChildPath>) -> Result<Vec<VersionMeta>> {
    let agent = owner(agent)?;
    known(db, &agent)?;
    let mut stmt = db.prepare_cached(&format!("{SELECT} WHERE agent = ?1 ORDER BY version"))?;
    let rows = stmt.query_map([agent.to_string()], decode)?;
    Ok(rows.map(|r| r.map(|v| v.meta)).collect::<rusqlite::Result<_>>()?)
}

/// The latest version if it is newer than `after`: the answer of one sync
/// request. `None`: nothing newer yet.
///
/// # Errors
///
/// [`DefError::NoAgent`]; SQLite failures.
pub fn newer(db: &Connection, agent: impl Into<ChildPath>, after: u64) -> Result<Option<Version>> {
    let latest = latest(db, agent)?;
    Ok((latest.meta.version > after).then_some(latest))
}

/// Adds `agent` to `agents` with `text` as its version 1. A subagent's row
/// has its parent, which must be in `agents`. An agent's name may not be a
/// run's, `run-<n>` ([`is_run_name`]).
///
/// # Errors
///
/// [`DefError::Exists`], [`DefError::NoAgent`] for a subagent's parent,
/// [`DefError::Invalid`]; SQLite failures. Nothing is written then.
pub fn add(
    db: &mut FleetDb,
    agent: impl Into<ChildPath>,
    text: &str,
    by: &str,
    comment: &str,
) -> Result<Saved> {
    let agent = owner(agent)?;
    if agent.kind() == Kind::Agent && is_run_name(agent.root().as_str()) {
        return Err(DefError::Invalid {
            errors: vec![FieldError::new(
                "name",
                Some(&toml::Value::String(agent.to_string())),
                "is reserved: run-<n> is the path of procedure run <n> (fleetd/procedures.md)",
                Some("another name, one that is not run- and digits".into()),
            )],
        });
    }
    transaction(db, |tx| {
        if exists(tx.db(), &agent.to_string())? {
            return Err(DefError::Exists { agent: agent.clone() });
        }
        first(tx, &agent, text, by, &Actor::Operator, comment)
    })
}

/// `PUT /v1/children/<name>/definition` (`fleetd/definitions.md`, "Child
/// definitions"): `text` as the next version of subagent `<parent>/<name>`,
/// saved by `agent:<parent>`. The first save adds its `agents` row. A
/// text equal to the latest adds no row.
///
/// # Errors
///
/// [`DefError::Invalid`] for a `name` that is no subagent's (A24) or a
/// text outside the parent's subset (A9); [`DefError::NoAgent`] for a
/// parent not in `agents`; SQLite failures. Nothing is written then.
pub fn save_child(db: &mut FleetDb, parent: &AgentName, name: &str, text: &str) -> Result<Saved> {
    let path = ChildPath::from(parent).subagent(name).map_err(|e| DefError::Invalid {
        errors: vec![FieldError::new(
            "name",
            Some(&toml::Value::String(name.to_owned())),
            e.to_string(),
            Some(
                "\"<agent>/<name>\", a <name> of [a-z0-9-]+ that does not start with sub- and is \
                 not stream or events"
                    .into(),
            ),
        )],
    })?;
    let actor = Actor::Agent(parent.clone());
    let by = actor.to_string();
    transaction(db, |tx| {
        if exists(tx.db(), &path.to_string())? {
            next(tx, &path, text, &by, &actor, "")
        } else {
            first(tx, &path, text, &by, &actor, "")
        }
    })
}

/// The `agents` row of `agent` and its version 1.
fn first(
    tx: &mut FleetTx<'_>,
    agent: &ChildPath,
    text: &str,
    by: &str,
    actor: &Actor,
    comment: &str,
) -> Result<Saved> {
    let parent = agent.parent().map(|p| p.to_string());
    if let Some(p) = &parent
        && !exists(tx.db(), p)?
    {
        return Err(DefError::NoAgent { agent: ChildPath::from(agent.root()) });
    }
    tx.db().execute(
        "INSERT INTO agents (name, created_at, parent) VALUES (?1, ?2, ?3)",
        params![agent.to_string(), tx.now().as_millis(), parent],
    )?;
    insert(tx, agent, 1, text, by, actor, comment)
}

/// Saves `text` as the agent's next version (`fleetd/definitions.md`, "Save
/// checks"). A text equal to the latest, once stamped, adds no row.
///
/// # Errors
///
/// [`DefError::NoAgent`], [`DefError::Invalid`]; SQLite failures. Nothing
/// is written then.
pub fn save(
    db: &mut FleetDb,
    agent: impl Into<ChildPath>,
    text: &str,
    by: &str,
    comment: &str,
) -> Result<Saved> {
    let agent = owner(agent)?;
    transaction(db, |tx| next(tx, &agent, text, by, &Actor::Operator, comment))
}

/// [`save`] by `by` of a text made from version `base` (the dashboard's
/// editor): `saved_by` and the event's actor are `by`.
///
/// # Errors
///
/// [`DefError::Stale`] when `base` is not the latest version; as [`save`].
/// Nothing is written then.
pub fn save_on(
    db: &mut FleetDb,
    agent: impl Into<ChildPath>,
    base: u64,
    text: &str,
    by: &Actor,
    comment: &str,
) -> Result<Saved> {
    let agent = owner(agent)?;
    transaction(db, |tx| {
        let latest = latest(tx.db(), &agent)?.meta.version;
        if base != latest {
            return Err(DefError::Stale { agent: agent.clone(), base, latest });
        }
        next(tx, &agent, text, &by.to_string(), by, comment)
    })
}

/// The save checks of `text` as the agent's next version, with no row
/// (the dashboard's Validate): the version a save would add, or `None`
/// when the text equals the latest, so a save would add nothing.
///
/// # Errors
///
/// [`DefError::NoAgent`], [`DefError::Invalid`]; SQLite failures.
pub fn validate(db: &Connection, agent: impl Into<ChildPath>, text: &str) -> Result<Option<u64>> {
    let agent = owner(agent)?;
    let latest = latest(db, &agent)?;
    let n = latest.meta.version;
    if stamp(text, n) == latest.text {
        return Ok(None);
    }
    checked(db, &agent, n + 1, text)?;
    Ok(Some(n + 1))
}

/// Saves the text of `version` as the agent's next version, by `revert`.
///
/// # Errors
///
/// As [`save`], and [`DefError::NoVersion`].
pub fn revert(
    db: &mut FleetDb,
    agent: impl Into<ChildPath>,
    version: u64,
    comment: &str,
) -> Result<Saved> {
    revert_by(db, agent, version, &Actor::Operator, comment)
}

/// [`revert`] with `by` as the actor of its `definition_saved` event. The
/// version's `saved_by` stays `revert`.
///
/// # Errors
///
/// As [`revert`].
pub fn revert_by(
    db: &mut FleetDb,
    agent: impl Into<ChildPath>,
    version: u64,
    by: &Actor,
    comment: &str,
) -> Result<Saved> {
    let agent = owner(agent)?;
    transaction(db, |tx| {
        let old = get(tx.db(), &agent, version)?;
        next(tx, &agent, &old.text, REVERT, by, comment)
    })
}

/// [`FleetDb::transaction`] with a [`DefError`]: a failure rolls back.
fn transaction<T>(db: &mut FleetDb, f: impl FnOnce(&mut FleetTx<'_>) -> Result<T>) -> Result<T> {
    let mut failed = None;
    let out = db.transaction(|tx| {
        f(tx).map_err(|e| {
            failed = Some(e);
            FleetError::Storage { detail: "rolled back".into() }
        })
    });
    out.map_err(|e| failed.take().unwrap_or(DefError::Fleet(e)))
}

fn next(
    tx: &mut FleetTx<'_>,
    agent: &ChildPath,
    text: &str,
    by: &str,
    actor: &Actor,
    comment: &str,
) -> Result<Saved> {
    let latest = latest(tx.db(), agent)?;
    if stamp(text, latest.meta.version) == latest.text {
        return Ok(Saved { version: latest, added: false });
    }
    insert(tx, agent, latest.meta.version + 1, text, by, actor, comment)
}

/// `text` stamped with `version`, if it passes the save checks: for a
/// subagent also check 6, `subset` against its parent's running definition
/// (A9).
fn checked(db: &Connection, agent: &ChildPath, version: u64, text: &str) -> Result<String> {
    let text = stamp(text, version);
    let def = check(&agent.to_string(), &text).map_err(|errors| DefError::Invalid { errors })?;
    if let Some(parent) = agent.parent() {
        subset(&running(db, &parent)?, &def).map_err(|errors| DefError::Invalid { errors })?;
    }
    if definition::number(&text) != Some(version) {
        // A `version` that stamp cannot see (inside a table, or quoted).
        return Err(DefError::Invalid {
            errors: vec![FieldError::new(
                "version",
                None,
                "is set where fleetd cannot replace it",
                Some("no version line, or a top-level `version = <n>`; fleetd sets it".into()),
            )],
        });
    }
    Ok(text)
}

/// Stamps `text` with `version`, checks it and inserts its row (saved by
/// `by`) and its `definition_saved` event (by `actor`).
fn insert(
    tx: &mut FleetTx<'_>,
    agent: &ChildPath,
    version: u64,
    text: &str,
    by: &str,
    actor: &Actor,
    comment: &str,
) -> Result<Saved> {
    let text = checked(tx.db(), agent, version, text)?;
    let meta = VersionMeta {
        agent: agent.clone(),
        version,
        sha256: crate::Hash::of(text.as_bytes()),
        saved_at: tx.now(),
        saved_by: by.to_owned(),
        comment: comment.to_owned(),
    };
    tx.db().execute(
        "INSERT INTO definition_versions (agent, version, text, sha256, saved_at, saved_by, comment)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            agent.to_string(),
            n(version),
            text,
            meta.sha256.as_str(),
            meta.saved_at.as_millis(),
            by,
            comment
        ],
    )?;
    let saved = DefinitionSaved { agent: agent.clone(), version };
    tx.append(actor, Some(&agent.to_string()), &saved)?;
    Ok(Saved { version: Version { meta, text }, added: true })
}

/// `parent`'s running definition (`fleetd/definitions.md`, "Running
/// version"): the text of the last `definition_loaded` in its replica, in
/// the directory of `fleet.db`. A parent whose replica has none, or one
/// that this binary cannot parse, is checked against its latest version.
fn running(db: &Connection, parent: &ChildPath) -> Result<Definition> {
    let data = db.path().map(Path::new).and_then(Path::parent);
    let file = data.map(|d| replica::file(d, &parent.to_string()));
    let text = file.and_then(|f| replica::running_text(&f).ok().flatten());
    if let Some(def) = text.and_then(|t| definition::parse(&t).ok()) {
        return Ok(def);
    }
    let latest = latest(db, parent)?;
    definition::parse(&latest.text).map_err(|errors| DefError::Invalid { errors })
}
