//! The machine registry and the signed-request rules of `:8081`
//! (`fleetd/self-hosted.md`, "Agent/Pass auth on `:8081`", "One-time
//! enrollment" and "Machine registry schema"): the `machines` and
//! `machine_nonces` tables, the canonical string a machine signs, and the
//! invite, enroll, revoke and nonce operations. The Ed25519 verification and
//! the HTTP layer are fleetd's (`fleetd::machines`).
//!
//! - `machines`: one row per machine, `agent` or `pass`, `invited`,
//!   `enrolled` or `revoked`. Only `SHA-256(join_token)` is stored, never
//!   the token.
//! - `machine_nonces`: every `(machine, nonce)` accepted inside the replay
//!   window of `2 * skew_seconds`, pruned as it expires.

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{FleetDb, FleetError, Result, Schema};

/// The header naming the machine (`fleetd/self-hosted.md`, "Agent/Pass auth
/// on `:8081`").
pub const HDR_MACHINE: &str = "x-daffy-machine";
/// The request's creation time, in decimal Unix seconds.
pub const HDR_TIMESTAMP: &str = "x-daffy-timestamp";
/// 16 random bytes as 32 lowercase hex characters, unique per machine inside
/// `2 * skew_window`.
pub const HDR_NONCE: &str = "x-daffy-nonce";
/// SHA-256 of the raw request body, as 64 lowercase hex characters.
pub const HDR_BODY_SHA256: &str = "x-daffy-body-sha256";
/// The Ed25519 signature over [`canonical_string`], 128 lowercase hex
/// characters.
pub const HDR_SIGNATURE: &str = "x-daffy-signature";

/// The default skew window of `X-Daffy-Timestamp`, in seconds.
pub const DEFAULT_SKEW_SECONDS: i64 = 300;
/// The default join-token lifetime of a durable agent, in seconds (24 h).
pub const DEFAULT_AGENT_JOIN_TTL: i64 = 86_400;
/// The default join-token lifetime of an ephemeral pass, in seconds (10 min).
pub const DEFAULT_PASS_JOIN_TTL: i64 = 600;

/// The machines feature's tables (`fleetd/self-hosted.md`, "Machine registry
/// schema (`fleet.db`)").
pub const SCHEMA: Schema = Schema {
    feature: "machines",
    migrations: &[
        // 1: the machine registry and the replay window.
        "CREATE TABLE IF NOT EXISTS machines (
           name           TEXT PRIMARY KEY,
           kind           TEXT NOT NULL CHECK (kind IN ('agent', 'pass')),
           standing       TEXT NOT NULL CHECK (standing IN ('invited', 'enrolled', 'revoked')),
           public_key     BLOB,
           join_hash      BLOB,
           join_expires   INTEGER,
           consumed_at    INTEGER,
           created_at     INTEGER NOT NULL,
           revoked_at     INTEGER
         );
         CREATE TABLE IF NOT EXISTS machine_nonces (
           machine        TEXT NOT NULL,
           nonce          BLOB NOT NULL,
           expires_at     INTEGER NOT NULL,
           PRIMARY KEY (machine, nonce)
         );",
    ],
};

/// The SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut out = [0_u8; 32];
    out.copy_from_slice(Sha256::digest(bytes).as_slice());
    out
}

/// The SHA-256 digest of `bytes` as 64 lowercase hex characters.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(&sha256_bytes(bytes))
}

/// `bytes` as lowercase hex, two characters per byte.
#[must_use]
pub fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

/// The bytes of lowercase hex `s`, or `None` when `s` is not an even number
/// of lowercase hex characters.
#[must_use]
pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let (pairs, rest) = s.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(pairs.len());
    for &[hi, lo] in pairs {
        out.push((hex_digit(hi)? << 4) | hex_digit(lo)?);
    }
    Some(out)
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

/// The canonical string a machine signs: `daffy-v1`, then the uppercase
/// method, the raw path and query, the machine, the timestamp, the nonce and
/// the body hash, each on its own line, UTF-8, with no trailing newline.
#[must_use]
pub fn canonical_string(
    method: &str,
    path_and_query: &str,
    machine: &str,
    timestamp: i64,
    nonce: &str,
    body_sha256: &str,
) -> String {
    format!("daffy-v1\n{method}\n{path_and_query}\n{machine}\n{timestamp}\n{nonce}\n{body_sha256}")
}

/// `a == b` in a time that does not depend on where they differ.
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0_u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// What a machine is: a durable agent or an ephemeral procedure pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MachineKind {
    /// A durable agent's VM.
    Agent,
    /// An ephemeral procedure pass's VM.
    Pass,
}

impl MachineKind {
    /// The `kind` column.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Pass => "pass",
        }
    }

    /// The kind named `s` (`agent` or `pass`), if it is one.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "agent" => Some(Self::Agent),
            "pass" => Some(Self::Pass),
            _ => None,
        }
    }
}

/// Where a machine is in its life: invited (a join token is live), enrolled
/// (its public key may sign `:8081` requests) or revoked (refused for good).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MachineStanding {
    /// A join token was issued and not yet consumed.
    Invited,
    /// A public key was enrolled; its signatures verify.
    Enrolled,
    /// Refused for good: `401 revoked`, and no re-enrollment.
    Revoked,
}

impl MachineStanding {
    /// The `standing` column.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invited => "invited",
            Self::Enrolled => "enrolled",
            Self::Revoked => "revoked",
        }
    }

    /// The standing named `s` (`invited`, `enrolled` or `revoked`), if it
    /// is one.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "invited" => Some(Self::Invited),
            "enrolled" => Some(Self::Enrolled),
            "revoked" => Some(Self::Revoked),
            _ => None,
        }
    }
}

/// One `machines` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineRecord {
    pub name: String,
    pub kind: MachineKind,
    pub standing: MachineStanding,
    /// The 32-byte Ed25519 public key, once enrolled.
    pub public_key: Option<Vec<u8>>,
    /// `SHA-256(join_token)` while the machine is invited; cleared on
    /// enrollment and revocation.
    pub join_hash: Option<Vec<u8>>,
    /// When the join token expires, Unix seconds.
    pub join_expires: Option<i64>,
    /// When the join token was consumed, Unix seconds.
    pub consumed_at: Option<i64>,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
}

/// The body of `POST /v1/enroll` (`fleetd/self-hosted.md`, "One-time
/// enrollment").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollRequest {
    pub machine: String,
    pub join_token: String,
    /// The 32-byte Ed25519 public key as 64 lowercase hex characters.
    pub public_key: String,
}

/// The `200 OK` body of `POST /v1/enroll`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Enrolled {
    pub machine: String,
    pub kind: MachineKind,
    /// When the token was consumed, Unix seconds.
    pub enrolled_at: i64,
}

/// Why an invite, enroll or revoke was refused.
#[derive(Debug, thiserror::Error)]
pub enum EnrollError {
    /// A field is empty or malformed.
    #[error("{0}")]
    InvalidRequest(String),
    /// `public_key` is not 64 lowercase hex characters (32 bytes).
    #[error("public_key is not 64 lowercase hex characters")]
    InvalidKey,
    /// No machine of that name, or the join token does not match.
    #[error("join token is not valid for this machine")]
    InvalidToken,
    /// The join token's lifetime is over.
    #[error("join token has expired")]
    ExpiredToken,
    /// The machine already consumed its join token, or is enrolled.
    #[error("machine is already enrolled")]
    AlreadyEnrolled,
    /// The machine is revoked and cannot enroll again.
    #[error("machine is revoked")]
    Revoked,
    /// SQLite or IO failure.
    #[error(transparent)]
    Db(#[from] FleetError),
}

impl EnrollError {
    /// The HTTP status of `POST /v1/enroll`'s refusal: `400`, `401`, `409`,
    /// or `500` for a DB failure.
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            Self::InvalidRequest(_) | Self::InvalidKey => 400,
            Self::InvalidToken | Self::ExpiredToken => 401,
            Self::AlreadyEnrolled | Self::Revoked => 409,
            Self::Db(_) => 500,
        }
    }

    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "invalid_request",
            Self::InvalidKey => "invalid_key",
            Self::InvalidToken => "invalid_token",
            Self::ExpiredToken => "expired_token",
            Self::AlreadyEnrolled => "already_enrolled",
            Self::Revoked => "revoked",
            Self::Db(e) => e.code(),
        }
    }

    /// What the caller can do about it.
    #[must_use]
    pub fn hint(&self) -> Option<String> {
        let key = "send the Ed25519 public key as 64 lowercase hex characters";
        matches!(self, Self::InvalidKey).then_some(key.to_owned())
    }
}

/// Why a signed `:8081` request is refused (`401`, or `500` for a DB
/// failure).
#[derive(Debug, thiserror::Error)]
pub enum AuthReject {
    /// A required header is absent.
    #[error("missing header {0}")]
    MissingHeader(&'static str),
    /// A header is present but malformed, or appears more than once.
    #[error("malformed header {0}")]
    InvalidHeader(&'static str),
    /// No enrolled machine has the named machine's name.
    #[error("unknown machine")]
    UnknownMachine,
    /// The machine is revoked.
    #[error("machine is revoked")]
    Revoked,
    /// The timestamp is outside the skew window; the body says the server's
    /// Unix time so the caller can see the clock skew.
    #[error("timestamp is outside the skew window; server time is {server_time}")]
    Stale { server_time: i64 },
    /// The `(machine, nonce)` pair was already accepted inside the replay
    /// window.
    #[error("nonce was already used")]
    Replayed,
    /// The body's SHA-256 does not match `X-Daffy-Body-SHA256`.
    #[error("body does not match x-daffy-body-sha256")]
    BodyHashMismatch,
    /// The Ed25519 signature does not verify.
    #[error("signature does not verify")]
    BadSignature,
    /// SQLite or IO failure.
    #[error(transparent)]
    Db(#[from] FleetError),
}

impl AuthReject {
    /// The HTTP status: `401` for a refused request, `500` for a DB failure.
    #[must_use]
    pub fn status(&self) -> u16 {
        if matches!(self, Self::Db(_)) { 500 } else { 401 }
    }

    /// Stable machine-readable code. Never rename one. A body hash mismatch
    /// is `bad_signature` on the wire, as `fleetd/self-hosted.md`, "Tests"
    /// asks of any tampered byte.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::MissingHeader(_) => "missing_header",
            Self::InvalidHeader(_) => "invalid_header",
            Self::UnknownMachine => "unknown_machine",
            Self::Revoked => "revoked",
            Self::Stale { .. } => "stale",
            Self::Replayed => "replayed",
            Self::BodyHashMismatch | Self::BadSignature => "bad_signature",
            Self::Db(e) => e.code(),
        }
    }

    /// What the caller can do about it: the server's Unix time for a stale
    /// timestamp.
    #[must_use]
    pub fn hint(&self) -> Option<String> {
        let Self::Stale { server_time } = self else { return None };
        Some(format!("sync the clock: the server time is {server_time} Unix seconds"))
    }
}

const SELECT: &str = "SELECT name, kind, standing, public_key, join_hash, join_expires, \
                      consumed_at, created_at, revoked_at FROM machines";

/// A `machines` column whose text is not one of its enum's values.
#[derive(Debug, thiserror::Error)]
#[error("machines: {column} {value:?} of {name}")]
struct BadColumn {
    column: &'static str,
    value: String,
    name: String,
}

fn bad_column(column: &'static str, value: &str, name: &str) -> rusqlite::Error {
    let err = BadColumn { column, value: value.to_owned(), name: name.to_owned() };
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(err))
}

fn decode_row(r: &Row<'_>) -> rusqlite::Result<MachineRecord> {
    let name: String = r.get(0)?;
    let kind_text: String = r.get(1)?;
    let standing_text: String = r.get(2)?;
    let Some(kind) = MachineKind::parse(&kind_text) else {
        return Err(bad_column("kind", &kind_text, &name));
    };
    let Some(standing) = MachineStanding::parse(&standing_text) else {
        return Err(bad_column("standing", &standing_text, &name));
    };
    Ok(MachineRecord {
        name,
        kind,
        standing,
        public_key: r.get(3)?,
        join_hash: r.get(4)?,
        join_expires: r.get(5)?,
        consumed_at: r.get(6)?,
        created_at: r.get(7)?,
        revoked_at: r.get(8)?,
    })
}

fn select_row(conn: &Connection, name: &str) -> Result<Option<MachineRecord>> {
    let sql = format!("{SELECT} WHERE name = ?1");
    Ok(conn.query_row(&sql, [name], decode_row).optional()?)
}

/// The 32 bytes of a `public_key` in 64 lowercase hex characters.
fn public_key_of(s: &str) -> Option<[u8; 32]> {
    hex_decode(s)?.try_into().ok()
}

/// The `machines` row of `name`, if there is one.
///
/// # Errors
///
/// SQLite failures; a stored `kind` or `standing` that is neither of its
/// values.
pub fn get_machine(db: &FleetDb, name: &str) -> Result<Option<MachineRecord>> {
    select_row(db.db(), name)
}

/// Every machine of the registry, ordered by `name`, each without its join
/// token hash: the rows of `machine_ls`.
///
/// # Errors
///
/// SQLite failures; a stored `kind` or `standing` that is neither of its
/// values.
pub fn list_machines(db: &FleetDb) -> Result<Vec<MachineRecord>> {
    let mut stmt = db.db().prepare(&format!("{SELECT} ORDER BY name ASC"))?;
    let mut rows =
        stmt.query_map([], decode_row)?.collect::<rusqlite::Result<Vec<MachineRecord>>>()?;
    for m in &mut rows {
        m.join_hash = None;
    }
    Ok(rows)
}

/// Invites `name` with a one-time `join_token` that expires at `expires_at`
/// (Unix seconds): stores only `SHA-256(join_token)`, never the token. A new
/// machine is `invited`; re-inviting an `invited` machine replaces its token
/// and kind. A revoked or enrolled machine is refused.
///
/// # Errors
///
/// [`EnrollError::InvalidRequest`] for an empty `name` or `join_token`,
/// [`EnrollError::Revoked`] or [`EnrollError::AlreadyEnrolled`] for a machine
/// that cannot be invited again; SQLite failures.
pub fn invite_machine(
    db: &mut FleetDb,
    name: &str,
    kind: MachineKind,
    join_token: &str,
    expires_at: i64,
    now: i64,
) -> Result<(), EnrollError> {
    if name.is_empty() {
        return Err(EnrollError::InvalidRequest("machine name is empty".into()));
    }
    if join_token.is_empty() {
        return Err(EnrollError::InvalidRequest("join token is empty".into()));
    }
    let join_hash = sha256_bytes(join_token.as_bytes());
    db.transaction(|tx| {
        let conn = tx.db();
        match select_row(conn, name)? {
            Some(m) if m.standing == MachineStanding::Revoked => Ok(Err(EnrollError::Revoked)),
            Some(m) if m.standing == MachineStanding::Enrolled || m.consumed_at.is_some() => {
                Ok(Err(EnrollError::AlreadyEnrolled))
            }
            Some(_) => {
                conn.execute(
                    "UPDATE machines SET kind = ?2, join_hash = ?3, join_expires = ?4
                     WHERE name = ?1",
                    params![name, kind.as_str(), join_hash.as_slice(), expires_at],
                )?;
                Ok(Ok(()))
            }
            None => {
                conn.execute(
                    "INSERT INTO machines (name, kind, standing, join_hash, join_expires,
                     created_at) VALUES (?1, ?2, 'invited', ?3, ?4, ?5)",
                    params![name, kind.as_str(), join_hash.as_slice(), expires_at, now],
                )?;
                Ok(Ok(()))
            }
        }
    })?
}

/// Consumes `req`'s one-time join token and enrolls the machine with
/// `req.public_key`, in one transaction: the machine must be `invited` with
/// no consumed token and not `revoked`, `req.public_key` must be 32 bytes of
/// lowercase hex, `SHA-256(req.join_token)` must equal the stored hash in
/// constant time, and `join_expires` must be past `now`. Then `standing` is
/// `enrolled`, `public_key` and `consumed_at` are set, and the join token is
/// cleared.
///
/// # Errors
///
/// [`EnrollError::InvalidToken`] for an unknown machine or a wrong token,
/// [`EnrollError::Revoked`] for a revoked machine,
/// [`EnrollError::AlreadyEnrolled`] for an enrolled one,
/// [`EnrollError::InvalidKey`] for a bad `public_key`,
/// [`EnrollError::ExpiredToken`] for an expired token; SQLite failures.
pub fn enroll_machine(
    db: &mut FleetDb,
    req: &EnrollRequest,
    now: i64,
) -> Result<Enrolled, EnrollError> {
    db.transaction(|tx| {
        let conn = tx.db();
        let Some(m) = select_row(conn, &req.machine)? else {
            return Ok(Err(EnrollError::InvalidToken));
        };
        match m.standing {
            MachineStanding::Revoked => return Ok(Err(EnrollError::Revoked)),
            MachineStanding::Enrolled => return Ok(Err(EnrollError::AlreadyEnrolled)),
            MachineStanding::Invited => {}
        }
        if m.consumed_at.is_some() {
            return Ok(Err(EnrollError::AlreadyEnrolled));
        }
        let Some(public_key) = public_key_of(&req.public_key) else {
            return Ok(Err(EnrollError::InvalidKey));
        };
        let hash = sha256_bytes(req.join_token.as_bytes());
        let stored = m.join_hash.as_deref().unwrap_or_default();
        if !constant_time_eq(&hash, stored) {
            return Ok(Err(EnrollError::InvalidToken));
        }
        if m.join_expires.is_none_or(|expires| expires <= now) {
            return Ok(Err(EnrollError::ExpiredToken));
        }
        conn.execute(
            "UPDATE machines SET standing = 'enrolled', public_key = ?2, consumed_at = ?3,
             join_hash = NULL, join_expires = NULL WHERE name = ?1",
            params![req.machine, public_key.as_slice(), now],
        )?;
        Ok(Ok(Enrolled { machine: m.name, kind: m.kind, enrolled_at: now }))
    })?
}

/// Revokes `name`: `standing = revoked`, `revoked_at = now` (the first
/// revoke time sticks), and the join token is cleared, so future `/v1/*`
/// requests are `401 revoked` and re-enrollment is `409`. `false` when no
/// machine has that name.
///
/// # Errors
///
/// SQLite failures.
pub fn revoke_machine(db: &mut FleetDb, name: &str, now: i64) -> Result<bool> {
    let changed = db.transaction(|tx| {
        Ok(tx.db().execute(
            "UPDATE machines SET standing = 'revoked', revoked_at = COALESCE(revoked_at, ?2),
             join_hash = NULL, join_expires = NULL WHERE name = ?1",
            params![name, now],
        )?)
    })?;
    Ok(changed != 0)
}

/// Records `(machine, nonce)` inside the replay window of `2 * skew_seconds`
/// in one transaction, pruning expired nonces first: `true` when the nonce is
/// fresh (now recorded), `false` when it was already seen inside the window
/// (a replay).
///
/// # Errors
///
/// SQLite failures.
pub fn check_and_record_nonce(
    db: &mut FleetDb,
    machine: &str,
    nonce: &[u8],
    now: i64,
    skew_seconds: i64,
) -> Result<bool> {
    let expires_at = now.saturating_add(skew_seconds.saturating_mul(2));
    let inserted = db.transaction(|tx| {
        let conn = tx.db();
        conn.execute("DELETE FROM machine_nonces WHERE expires_at <= ?1", [now])?;
        Ok(conn.execute(
            "INSERT OR IGNORE INTO machine_nonces (machine, nonce, expires_at)
             VALUES (?1, ?2, ?3)",
            params![machine, nonce, expires_at],
        )?)
    })?;
    Ok(inserted != 0)
}

#[cfg(test)]
mod tests;
