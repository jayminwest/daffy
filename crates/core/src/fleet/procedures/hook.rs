//! The trigger URL (`fleetd/procedures.md`, "Trigger URL"): its tokens
//! and the check of a request.
//!
//! A token is `dfp_` and 43 base64url characters (32 random bytes the
//! caller gives). fleetd keeps its sha256 and its first 8 characters, the
//! prefix that names it; `daffy proc token add` prints it once. A refused
//! request is one `proc_url_refused` row per procedure and code per
//! `supervision.alert_quiet` ([`url_refused`]), so a stranger cannot make
//! `fleet.db` grow.

use std::time::Duration;

use base64::Engine as _;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::store::{live, transaction};
use super::{ProcedureError, latest};
use crate::fleet::{Actor, FleetDb, FleetKind};
use crate::{Hash, Timestamp};

type Result<T> = std::result::Result<T, ProcedureError>;

/// What every token starts with.
pub const TOKEN_PREFIX: &str = "dfp_";
/// The characters of a token that name it.
const PREFIX_LEN: usize = 8;

/// A token `add` made: the only time its text is shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewToken {
    pub procedure: String,
    pub id: i64,
    pub prefix: String,
    pub token: String,
}

/// One row of `procedure_tokens`, without its hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenRow {
    pub id: i64,
    pub prefix: String,
    pub created_at: Timestamp,
    pub created_by: String,
    pub revoked_at: Option<Timestamp>,
    pub revoked_by: Option<String>,
}

/// Kind `proc_token_added`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcTokenAdded {
    pub procedure: String,
    pub id: i64,
    pub prefix: String,
}

impl FleetKind for ProcTokenAdded {
    const KIND: &'static str = "proc_token_added";
    const V: u32 = 1;
}

/// Kind `proc_token_revoked`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcTokenRevoked {
    pub procedure: String,
    pub prefix: String,
}

impl FleetKind for ProcTokenRevoked {
    const KIND: &'static str = "proc_token_revoked";
    const V: u32 = 1;
}

/// Kind `proc_url_refused`: a trigger URL request that queued no run.
/// `procedure` is empty for a name that is no procedure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcUrlRefused {
    pub procedure: String,
    pub code: String,
}

impl FleetKind for ProcUrlRefused {
    const KIND: &'static str = "proc_url_refused";
    const V: u32 = 1;
}

/// The text of the token of `bytes`.
#[must_use]
pub fn token_text(bytes: &[u8; 32]) -> String {
    format!("{TOKEN_PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// Adds a token of `bytes` to procedure `name`, by `by`. At most `max`
/// (`daffy.fleet.proc.maxTokens`) are live per procedure.
///
/// # Errors
///
/// [`ProcedureError::NotFound`], [`ProcedureError::Deleted`];
/// `conflict` at `max` live tokens; SQLite failures.
pub fn add_token(
    db: &mut FleetDb,
    name: &str,
    by: &Actor,
    bytes: &[u8; 32],
    max: u32,
) -> Result<NewToken> {
    let token = token_text(bytes);
    transaction(db, |tx| {
        live(tx.db(), name)?;
        let n: u32 = tx.db().query_row(
            "SELECT COUNT(*) FROM procedure_tokens WHERE procedure = ?1 AND revoked_at IS NULL",
            [name],
            |r| r.get(0),
        )?;
        if n >= max {
            return Err(ProcedureError::refused(
                "conflict",
                format!(
                    "procedure {name} has {n} live tokens (daffy.fleet.proc.maxTokens is {max})"
                ),
                &format!("revoke one with 'daffy proc token rm {name} <prefix>'"),
            ));
        }
        let prefix = token[..PREFIX_LEN].to_owned();
        tx.db().execute(
            "INSERT INTO procedure_tokens (procedure, hash, prefix, created_at, created_by)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                name,
                Hash::of(token.as_bytes()).hex(),
                prefix,
                tx.now().as_millis(),
                by.to_string()
            ],
        )?;
        let id = tx.db().last_insert_rowid();
        let row = ProcTokenAdded { procedure: name.to_owned(), id, prefix: prefix.clone() };
        tx.append(by, None, &row)?;
        Ok(NewToken { procedure: name.to_owned(), id, prefix, token: token.clone() })
    })
}

/// Procedure `name`'s tokens, live and revoked, oldest first.
///
/// # Errors
///
/// [`ProcedureError::NotFound`]; SQLite failures.
pub fn tokens(db: &Connection, name: &str) -> Result<Vec<TokenRow>> {
    super::store::known(db, name)?;
    let mut stmt = db.prepare_cached(
        "SELECT id, prefix, created_at, created_by, revoked_at, revoked_by
           FROM procedure_tokens WHERE procedure = ?1 ORDER BY id",
    )?;
    let rows = stmt.query_map([name], |r| {
        Ok(TokenRow {
            id: r.get(0)?,
            prefix: r.get(1)?,
            created_at: Timestamp(r.get(2)?),
            created_by: r.get(3)?,
            revoked_at: r.get::<_, Option<i64>>(4)?.map(Timestamp),
            revoked_by: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Revokes procedure `name`'s live tokens with `prefix`.
///
/// # Errors
///
/// `not_found` when no live token has it; SQLite failures.
pub fn revoke_token(db: &mut FleetDb, name: &str, prefix: &str, by: &Actor) -> Result<()> {
    transaction(db, |tx| {
        super::store::known(tx.db(), name)?;
        let n = tx.db().execute(
            "UPDATE procedure_tokens SET revoked_at = ?3, revoked_by = ?4
              WHERE procedure = ?1 AND prefix = ?2 AND revoked_at IS NULL",
            params![name, prefix, tx.now().as_millis(), by.to_string()],
        )?;
        if n == 0 {
            return Err(ProcedureError::refused(
                "not_found",
                format!("procedure {name} has no live token {prefix}"),
                &format!("'daffy proc token ls {name}' lists them"),
            ));
        }
        let row = ProcTokenRevoked { procedure: name.to_owned(), prefix: prefix.to_owned() };
        tx.append(by, None, &row)?;
        Ok(())
    })
}

/// What a trigger URL request may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// No such procedure, a deleted one, or no live token of it matches:
    /// one answer, so a stranger learns nothing.
    Unauthorized,
    /// `trigger.url` is `false` in the latest version, or it is disabled.
    Off,
    /// Queue a run.
    Open,
}

/// The gate of a request for procedure `name` with bearer `token`. Each
/// live token is compared in constant time.
///
/// # Errors
///
/// SQLite failures; a version that is not readable.
pub fn gate(db: &Connection, name: &str, token: &str) -> Result<Gate> {
    let row: Option<(bool, Option<i64>)> = db
        .query_row("SELECT enabled, deleted_at FROM procedures WHERE name = ?1", [name], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let Some((enabled, None)) = row else { return Ok(Gate::Unauthorized) };
    let given = Hash::of(token.as_bytes());
    let mut stmt = db.prepare_cached(
        "SELECT hash FROM procedure_tokens WHERE procedure = ?1 AND revoked_at IS NULL",
    )?;
    let hashes = stmt.query_map([name], |r| r.get::<_, String>(0))?;
    let mut ok = false;
    for h in hashes {
        ok |= same(h?.as_bytes(), given.hex().as_bytes());
    }
    if !ok {
        return Ok(Gate::Unauthorized);
    }
    Ok(if enabled && latest(db, name)?.meta.trigger.url { Gate::Open } else { Gate::Off })
}

/// `a == b` in a time that depends only on their lengths.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Records a refused trigger URL request for `name` with `code`, unless a
/// row of the same procedure and code is younger than `quiet`. A name that
/// is no procedure is recorded as the empty one, so strangers' names write
/// one row per code. Whether it wrote one.
///
/// # Errors
///
/// SQLite failures.
pub fn url_refused(db: &mut FleetDb, name: &str, code: &str, quiet: Duration) -> Result<bool> {
    transaction(db, |tx| {
        let known: Option<i64> = tx
            .db()
            .query_row("SELECT 1 FROM procedures WHERE name = ?1", [name], |r| r.get(0))
            .optional()?;
        let procedure = if known.is_some() { name } else { "" };
        let since = tx.now().as_millis() - i64::try_from(quiet.as_millis()).unwrap_or(i64::MAX);
        let recent: Option<i64> = tx
            .db()
            .query_row(
                "SELECT 1 FROM fleet_events WHERE kind = 'proc_url_refused' AND ts > ?1
                   AND json_extract(payload, '$.procedure') = ?2
                   AND json_extract(payload, '$.code') = ?3 LIMIT 1",
                params![since, procedure, code],
                |r| r.get(0),
            )
            .optional()?;
        if recent.is_some() {
            return Ok(false);
        }
        let row = ProcUrlRefused { procedure: procedure.to_owned(), code: code.to_owned() };
        tx.append(&Actor::Fleetd, None, &row)?;
        Ok(true)
    })
}
