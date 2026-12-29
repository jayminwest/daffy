//! The attachments (`chat_blobs`): content-addressed bytes in `fleet.db`,
//! beside the messages, so a send and its files are one transaction and a
//! redaction drops the files nothing refers to any more.
//!
//! A blob is its SHA-256: two uploads of the same bytes are one row, and the
//! web UI serves them same-origin at `/chat/blobs/<hash>` (no upload host,
//! P6).

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, params};

use super::policy::{
    AttachRefused, AttachmentMeta, ChatCaller, MAX_BLOB_BYTES, SendRefused, may_post,
};
use super::types::BlobHash;
use crate::Timestamp;
use crate::fleet::{FleetDb, FleetError};

/// The metadata of a blob.
const META: &str = "SELECT name, mime, bytes FROM chat_blobs WHERE hash = ?1";

/// A blob and its metadata.
const BLOB: &str = "SELECT name, mime, bytes, data FROM chat_blobs WHERE hash = ?1";

/// The insert of a blob; the same bytes are one row, with this upload's
/// name and type.
const INSERT: &str = "INSERT INTO chat_blobs (hash, name, mime, bytes, data, created_at)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
     ON CONFLICT(hash) DO UPDATE SET name = excluded.name, mime = excluded.mime";

/// The hashes a live message still refers to.
const LIVE: &str = "SELECT blobs_json FROM chat_messages WHERE redacted_at IS NULL";

/// Every stored blob's hash.
const ALL: &str = "SELECT hash FROM chat_blobs";

/// Why an attachment was not stored.
#[derive(Debug, thiserror::Error)]
pub enum AttachError {
    /// The caller may not write.
    #[error(transparent)]
    Send(#[from] SendRefused),
    /// The file itself: too large, or unreadable.
    #[error(transparent)]
    Refused(#[from] AttachRefused),
    /// `fleet.db` failed; nothing was stored.
    #[error(transparent)]
    Db(#[from] FleetError),
}

/// Stores `data` as a blob called `name` of type `mime`, and gives its
/// metadata. Storing the same bytes again keeps the row's `data` and takes
/// this upload's name and type.
///
/// # Errors
///
/// [`AttachRefused::TooLarge`] over [`MAX_BLOB_BYTES`],
/// [`SendRefused::ReadOnlyOperator`] for a caller that may not write, and
/// `fleet.db` failures.
pub fn store_blob(
    db: &mut FleetDb,
    caller: &ChatCaller,
    name: &str,
    mime: &str,
    data: &[u8],
    now: Timestamp,
) -> Result<AttachmentMeta, AttachError> {
    let _sender = may_post(caller)?;
    let bytes = u64::try_from(data.len()).unwrap_or(u64::MAX);
    if bytes > MAX_BLOB_BYTES {
        return Err(AttachRefused::TooLarge.into());
    }
    let meta = AttachmentMeta {
        hash: BlobHash::of(data),
        name: name.to_owned(),
        mime: mime.to_owned(),
        bytes,
    };
    db.transaction(|tx| {
        tx.db().execute(
            INSERT,
            params![
                meta.hash.as_str(),
                meta.name,
                meta.mime,
                i64::try_from(bytes).unwrap_or(i64::MAX),
                data,
                now.as_millis(),
            ],
        )?;
        Ok(())
    })?;
    Ok(meta)
}

/// The blob `hash` and its metadata.
///
/// # Errors
///
/// `fleet.db` failures.
pub fn fetch_blob(
    db: &FleetDb,
    hash: &BlobHash,
) -> Result<Option<(AttachmentMeta, Vec<u8>)>, FleetError> {
    let row: Option<(String, String, i64, Vec<u8>)> = db
        .db()
        .query_row(BLOB, [hash.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .optional()?;
    let Some((name, mime, bytes, data)) = row else { return Ok(None) };
    let meta = AttachmentMeta {
        hash: hash.clone(),
        name,
        mime,
        bytes: u64::try_from(bytes).unwrap_or(0),
    };
    Ok(Some((meta, data)))
}

/// The metadata of `hash`, if the blob is stored.
///
/// # Errors
///
/// `fleet.db` failures.
pub(super) fn meta(
    db: &Connection,
    hash: &BlobHash,
) -> Result<Option<AttachmentMeta>, FleetError> {
    let row: Option<(String, String, i64)> = db
        .query_row(META, [hash.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    Ok(row.map(|(name, mime, bytes)| AttachmentMeta {
        hash: hash.clone(),
        name,
        mime,
        bytes: u64::try_from(bytes).unwrap_or(0),
    }))
}

/// Deletes every blob that no live message refers to, and gives how many.
/// Call it in the transaction that cleared the message.
///
/// # Errors
///
/// `fleet.db` failures, and a `blobs_json` that is not a list of hashes.
pub(super) fn gc(db: &Connection) -> Result<usize, FleetError> {
    let live = live(db)?;
    let mut stmt = db.prepare_cached(ALL)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut dropped = 0;
    for row in rows {
        let hash = row?;
        if !live.contains(&hash) {
            dropped += db.execute("DELETE FROM chat_blobs WHERE hash = ?1", [&hash])?;
        }
    }
    Ok(dropped)
}

/// The hashes every live message still refers to.
fn live(db: &Connection) -> Result<BTreeSet<String>, FleetError> {
    let mut live = BTreeSet::new();
    let mut stmt = db.prepare_cached(LIVE)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    for row in rows {
        let hashes: Vec<String> = serde_json::from_str(&row?)?;
        live.extend(hashes);
    }
    Ok(live)
}
