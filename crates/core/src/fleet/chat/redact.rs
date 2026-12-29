//! Operator redaction (`plans/web-chat`, O16): a message's text and its
//! attachments are cleared in place, and the row stays, so a thread's replies
//! keep their parent. The blobs no live message refers to any more are
//! dropped in the same transaction.

use rusqlite::{OptionalExtension, params};

use super::blobs;
use super::policy::{ChatCaller, RedactRefused, redactor};
use super::types::MessageId;
use crate::Timestamp;
use crate::fleet::{FleetDb, FleetError};

/// The message a redaction is of.
const EXISTS: &str = "SELECT id FROM chat_messages WHERE id = ?1";

/// The redaction: the text and the blobs go, the row stays.
const REDACT: &str = "UPDATE chat_messages
        SET body = NULL, blobs_json = '[]', redacted_by = ?2, redacted_at = ?3
      WHERE id = ?1";

/// Why a redaction did not happen.
#[derive(Debug, thiserror::Error)]
pub enum RedactError {
    /// Chat refuses it.
    #[error(transparent)]
    Refused(#[from] RedactRefused),
    /// `fleet.db` failed; nothing changed.
    #[error(transparent)]
    Db(#[from] FleetError),
}

/// Redacts message `message` as `caller`: `body` becomes `NULL`,
/// `blobs_json` becomes `[]`, and `redacted_by` and `redacted_at` name the
/// operator and the time. The row and its `thread_id` stay, and the blobs no
/// live message refers to any more are deleted, in one transaction.
///
/// # Errors
///
/// [`RedactRefused::UnknownMessage`] when there is no such message,
/// [`RedactRefused::ReadOnlyOperator`] for a caller that may not redact, and
/// `fleet.db` failures.
pub fn redact(
    db: &mut FleetDb,
    message: MessageId,
    caller: &ChatCaller,
    now: Timestamp,
) -> Result<(), RedactError> {
    let by = redactor(caller)?;
    let found = db.transaction(|tx| {
        let there: Option<i64> = tx.db().query_row(EXISTS, [message.0], |r| r.get(0)).optional()?;
        if there.is_none() {
            return Ok(false);
        }
        tx.db().execute(REDACT, params![message.0, by, now.as_millis()])?;
        blobs::gc(tx.db())?;
        Ok(true)
    })?;
    if found { Ok(()) } else { Err(RedactRefused::UnknownMessage.into()) }
}
