//! The reads and the one write transaction of `procedure_versions`
//! (`fleetd/procedures.md`, "Save checks").

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{
    ProcedureError, ProcedureRestored, ProcedureSaved, REVERT, Rules, Saved, Version, VersionHead,
};
use crate::Timestamp;
use crate::fleet::definitions::{DefError, is_agent};
use crate::fleet::{Actor, AgentName, FleetDb, FleetError, FleetTx};
use crate::procedure::{self, Meta, MetaError, Procedure, Target, literal::Pos};
use crate::slack::tables::{self as slack, AppState};
use crate::units::format_duration;

type Result<T> = std::result::Result<T, ProcedureError>;

const SELECT: &str = "SELECT procedure, version, sha256, saved_at, saved_by, comment, text, meta \
                      FROM procedure_versions";

fn decode(r: &Row<'_>) -> rusqlite::Result<Version> {
    let bad = |i, e: &dyn std::fmt::Display| {
        rusqlite::Error::FromSqlConversionFailure(
            i,
            rusqlite::types::Type::Text,
            e.to_string().into(),
        )
    };
    let version: i64 = r.get(1)?;
    let sha: String = r.get(2)?;
    let meta: String = r.get(7)?;
    Ok(Version {
        head: VersionHead {
            procedure: r.get(0)?,
            version: u64::try_from(version).map_err(|e| bad(1, &e))?,
            sha256: sha.parse().map_err(|e| bad(2, &e))?,
            saved_at: Timestamp(r.get(3)?),
            saved_by: r.get(4)?,
            comment: r.get(5)?,
        },
        text: r.get(6)?,
        meta: serde_json::from_str(&meta).map_err(|e| bad(7, &e))?,
    })
}

fn n(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// `None`: no such procedure; else whether `rm` deleted it.
pub(super) fn deleted(db: &Connection, name: &str) -> Result<Option<bool>> {
    let found: Option<bool> = db
        .query_row("SELECT deleted_at IS NOT NULL FROM procedures WHERE name = ?1", [name], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(found)
}

/// The procedure is in `procedures`, deleted or not: its rows are readable.
pub(super) fn known(db: &Connection, name: &str) -> Result<()> {
    match deleted(db, name)? {
        Some(_) => Ok(()),
        None => Err(ProcedureError::NotFound { name: name.to_owned() }),
    }
}

/// The procedure is in `procedures` and not deleted: it takes writes.
pub(super) fn live(db: &Connection, name: &str) -> Result<()> {
    match deleted(db, name)? {
        Some(false) => Ok(()),
        Some(true) => Err(ProcedureError::Deleted { name: name.to_owned() }),
        None => Err(ProcedureError::NotFound { name: name.to_owned() }),
    }
}

/// The procedure's newest version.
///
/// # Errors
///
/// [`ProcedureError::NotFound`]; SQLite failures.
pub fn latest(db: &Connection, name: &str) -> Result<Version> {
    known(db, name)?;
    let sql = format!("{SELECT} WHERE procedure = ?1 ORDER BY version DESC LIMIT 1");
    let row = db.query_row(&sql, [name], decode).optional()?;
    row.ok_or(ProcedureError::NoVersion { name: name.to_owned(), version: 1 })
}

/// Version `version` of the procedure.
///
/// # Errors
///
/// [`ProcedureError::NotFound`], [`ProcedureError::NoVersion`]; SQLite failures.
pub fn get(db: &Connection, name: &str, version: u64) -> Result<Version> {
    known(db, name)?;
    let sql = format!("{SELECT} WHERE procedure = ?1 AND version = ?2");
    let row = db.query_row(&sql, params![name, n(version)], decode).optional()?;
    row.ok_or(ProcedureError::NoVersion { name: name.to_owned(), version })
}

/// Every version of the procedure, oldest first.
///
/// # Errors
///
/// [`ProcedureError::NotFound`]; SQLite failures.
pub fn list(db: &Connection, name: &str) -> Result<Vec<VersionHead>> {
    known(db, name)?;
    let mut stmt = db.prepare_cached(&format!("{SELECT} WHERE procedure = ?1 ORDER BY version"))?;
    let rows = stmt.query_map([name], decode)?;
    Ok(rows.map(|r| r.map(|v| v.head)).collect::<rusqlite::Result<_>>()?)
}

/// The save checks of `text` as a version of procedure `name`
/// (`fleetd/procedures.md`, "Save checks" 1 and 2): its size, its header,
/// meta `name` equal to `name`, `vm.size` and `limits.timeout` within
/// `rules`, and each agent it names in `agents`. The text's meta, or
/// every error.
///
/// Each `trigger.slack` agent must have a `registered` Slack app, read
/// from the `slack` feature's `slack_apps` (only when the meta has a
/// `trigger.slack`). Then check 3: the file compiles as a module with a
/// default export ([`procedure::check_script`]), in `QuickJS`, running
/// none of it. The trigger checks are [`super::triggers::check`]: each
/// `trigger.slack[].match` is a regex, and no procedure follows its own
/// `run_ended`.
///
/// # Errors
///
/// [`ProcedureError::Invalid`] with every [`MetaError`]; SQLite failures.
pub fn check(db: &Connection, name: &str, text: &str, rules: &Rules) -> Result<Meta> {
    let invalid = |errors| ProcedureError::Invalid { errors };
    if text.len() > rules.max_file {
        let problem = format!("the file is {} bytes, over the fleet's maxFile", text.len());
        let valid = format!("at most {} bytes", rules.max_file);
        return Err(invalid(vec![MetaError::new(
            "",
            Pos { line: 1, col: 1 },
            problem,
            Some(valid),
        )]));
    }
    let p = procedure::parse(text).map_err(invalid)?;
    let mut errors = Vec::new();
    let m = &p.meta;
    if m.name != name {
        let problem = format!("is {:?}, but the procedure is {name:?}", m.name);
        errors.push(p.error("name", problem, Some(format!("{name:?}"))));
    }
    if !rules.sizes.contains(&m.vm.size) {
        let problem = format!("{:?} is not a size of this fleet", m.vm.size);
        errors.push(p.error("vm.size", problem, Some(rules.sizes.join(", "))));
    }
    if m.limits.timeout > rules.max_timeout {
        let problem =
            format!("{} is over the fleet's maxTimeout", format_duration(m.limits.timeout));
        let valid = format!("at most {}", format_duration(rules.max_timeout));
        errors.push(p.error("limits.timeout", problem, Some(valid)));
    }
    for (field, agent) in agents(&p) {
        if !is_agent(db, &agent).map_err(|e| match e {
            DefError::Fleet(e) => ProcedureError::Fleet(e),
            other => ProcedureError::Fleet(FleetError::Storage { detail: other.to_string() }),
        })? {
            let problem = format!("{agent:?} is not an agent of this fleet");
            errors.push(p.error(&field, problem, Some("an agent in 'daffy def ls'".into())));
        }
    }
    for (i, s) in p.meta.trigger.slack.iter().enumerate() {
        let field = format!("trigger.slack[{i}].agent");
        if errors.iter().any(|e| e.field == field) {
            continue; // not an agent: said above
        }
        let app = slack::app(db, s.agent.as_str())?;
        if app.is_none_or(|a| a.state != AppState::Registered) {
            let problem = format!("{:?} has no registered Slack app", s.agent.as_str());
            let valid = "an agent whose 'daffy slack status' is registered".to_owned();
            errors.push(p.error(&field, problem, Some(valid)));
        }
    }
    errors.extend(super::triggers::check(&p, name));
    errors.extend(procedure::check_script(text).err());
    if errors.is_empty() { Ok(p.meta) } else { Err(invalid(errors)) }
}

/// Each agent the meta names, with its field.
fn agents(p: &Procedure) -> Vec<(String, AgentName)> {
    let t = &p.meta.trigger;
    let mut out: Vec<(String, AgentName)> = t
        .agents
        .iter()
        .enumerate()
        .map(|(i, a)| (format!("trigger.agents[{i}]"), a.clone()))
        .collect();
    out.extend(
        t.slack
            .iter()
            .enumerate()
            .map(|(i, s)| (format!("trigger.slack[{i}].agent"), s.agent.clone())),
    );
    let notify = &p.meta.notify;
    for (status, targets) in [
        ("succeeded", &notify.succeeded),
        ("failed", &notify.failed),
        ("cancelled", &notify.cancelled),
    ] {
        for (i, target) in targets.iter().enumerate() {
            if let Target::Agent(a) = target {
                out.push((format!("notify.{status}[{i}]"), a.clone()));
            }
        }
    }
    out
}

/// Adds procedure `name` with `text` as its version 1, saved by `by`.
///
/// A name that `rm` deleted comes back (`procedure_restored`): its
/// tombstone is cleared, `enabled` stays as it was, and `text` is saved
/// as its next version (no row when it equals the latest). Its versions
/// and runs were never deleted, so the numbers go on.
///
/// # Errors
///
/// [`ProcedureError::Exists`] for a live name, [`ProcedureError::Invalid`];
/// SQLite failures. Nothing is written then.
pub fn add(
    db: &mut FleetDb,
    name: &str,
    text: &str,
    by: &Actor,
    comment: &str,
    rules: &Rules,
) -> Result<Saved> {
    transaction(db, |tx| {
        match deleted(tx.db(), name)? {
            Some(false) => return Err(ProcedureError::Exists { name: name.to_owned() }),
            Some(true) => return restore(tx, name, text, by, comment, rules),
            None => {}
        }
        let meta = check(tx.db(), name, text, rules)?;
        tx.db().execute(
            "INSERT INTO procedures (name, created_at, created_by) VALUES (?1, ?2, ?3)",
            params![name, tx.now().as_millis(), by.to_string()],
        )?;
        let head = head(tx, name, 1, text, &by.to_string(), comment);
        insert(tx, head, text, &meta, by)
    })
}

/// Clears `name`'s tombstone, then saves `text` as its next version.
fn restore(
    tx: &mut FleetTx<'_>,
    name: &str,
    text: &str,
    by: &Actor,
    comment: &str,
    rules: &Rules,
) -> Result<Saved> {
    // Checked even when equal to the latest: the fleet may have changed.
    check(tx.db(), name, text, rules)?;
    tx.db().execute(
        "UPDATE procedures SET deleted_at = NULL, deleted_by = NULL WHERE name = ?1",
        [name],
    )?;
    tx.append(by, None, &ProcedureRestored { procedure: name.to_owned() })?;
    next(tx, name, text, &by.to_string(), by, comment, rules)
}

/// Saves `text` as the procedure's next version, by `by`. A text equal to
/// the latest adds no row.
///
/// # Errors
///
/// [`ProcedureError::NotFound`], [`ProcedureError::Deleted`],
/// [`ProcedureError::Invalid`]; SQLite failures. Nothing is written then.
pub fn save(
    db: &mut FleetDb,
    name: &str,
    text: &str,
    by: &Actor,
    comment: &str,
    rules: &Rules,
) -> Result<Saved> {
    transaction(db, |tx| next(tx, name, text, &by.to_string(), by, comment, rules))
}

/// [`save`], only when `base` (the version the text was made from) is
/// still the latest: the dashboard's editor, where two people may edit.
///
/// # Errors
///
/// [`ProcedureError::Stale`], and as [`save`]. Nothing is written then.
pub fn save_on(
    db: &mut FleetDb,
    name: &str,
    base: u64,
    text: &str,
    by: &Actor,
    comment: &str,
    rules: &Rules,
) -> Result<Saved> {
    transaction(db, |tx| {
        let latest = latest(tx.db(), name)?.head.version;
        if base != latest {
            return Err(ProcedureError::Stale { name: name.to_owned(), base, latest });
        }
        next(tx, name, text, &by.to_string(), by, comment, rules)
    })
}

/// Saves the text of `version` as the procedure's next version: its
/// `saved_by` is `revert`, its event's actor `by`. The text is checked
/// again: the fleet may have changed since.
///
/// # Errors
///
/// As [`save`], and [`ProcedureError::NoVersion`].
pub fn revert(
    db: &mut FleetDb,
    name: &str,
    version: u64,
    by: &Actor,
    comment: &str,
    rules: &Rules,
) -> Result<Saved> {
    transaction(db, |tx| {
        let old = get(tx.db(), name, version)?;
        next(tx, name, &old.text, REVERT, by, comment, rules)
    })
}

/// [`FleetDb::transaction`] with a [`ProcedureError`]: a failure rolls back.
pub(super) fn transaction<T>(
    db: &mut FleetDb,
    f: impl FnOnce(&mut FleetTx<'_>) -> Result<T>,
) -> Result<T> {
    let mut failed = None;
    let out = db.transaction(|tx| {
        f(tx).map_err(|e| {
            failed = Some(e);
            FleetError::Storage { detail: "rolled back".into() }
        })
    });
    out.map_err(|e| failed.take().unwrap_or(ProcedureError::Fleet(e)))
}

fn next(
    tx: &mut FleetTx<'_>,
    name: &str,
    text: &str,
    saved_by: &str,
    actor: &Actor,
    comment: &str,
    rules: &Rules,
) -> Result<Saved> {
    live(tx.db(), name)?;
    let latest = latest(tx.db(), name)?;
    if text == latest.text {
        return Ok(Saved { version: latest, added: false });
    }
    let meta = check(tx.db(), name, text, rules)?;
    let head = head(tx, name, latest.head.version + 1, text, saved_by, comment);
    insert(tx, head, text, &meta, actor)
}

fn head(
    tx: &FleetTx<'_>,
    name: &str,
    version: u64,
    text: &str,
    saved_by: &str,
    comment: &str,
) -> VersionHead {
    VersionHead {
        procedure: name.to_owned(),
        version,
        sha256: crate::Hash::of(text.as_bytes()),
        saved_at: tx.now(),
        saved_by: saved_by.to_owned(),
        comment: comment.to_owned(),
    }
}

/// Inserts the row and its `procedure_saved` event, by `actor`.
fn insert(
    tx: &mut FleetTx<'_>,
    head: VersionHead,
    text: &str,
    meta: &Meta,
    actor: &Actor,
) -> Result<Saved> {
    let json = serde_json::to_string(meta).map_err(FleetError::from)?;
    tx.db().execute(
        "INSERT INTO procedure_versions
           (procedure, version, text, sha256, meta, saved_at, saved_by, comment)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            head.procedure,
            n(head.version),
            text,
            head.sha256.as_str(),
            json,
            head.saved_at.as_millis(),
            head.saved_by,
            head.comment
        ],
    )?;
    let saved = ProcedureSaved { procedure: head.procedure.clone(), version: head.version };
    tx.append(actor, None, &saved)?;
    let version = Version { head, text: text.to_owned(), meta: meta.clone() };
    Ok(Saved { version, added: true })
}
