//! An operator's read cursor (`chat_reads`): the last message of a
//! conversation they have seen, and the badge the web UI shows for the rest.

use rusqlite::params;

use super::types::{Conversation, MessageId};
use crate::fleet::{FleetDb, FleetError};

/// The cursor of a conversation, moved forward only.
const MARK: &str = "INSERT INTO chat_reads (operator, conversation, last_message_id)
     VALUES (?1, ?2, ?3)
     ON CONFLICT(operator, conversation)
     DO UPDATE SET last_message_id = max(last_message_id, excluded.last_message_id)";

/// The messages after the cursor that the operator did not send.
const UNREAD: &str = "SELECT COUNT(*) FROM chat_messages
      WHERE conversation = ?1
        AND id > COALESCE((SELECT last_message_id FROM chat_reads
                            WHERE operator = ?2 AND conversation = ?1), 0)
        AND NOT (sender_kind = 'operator' AND sender_id = ?2)";

/// Moves the operator's cursor for `conversation` to `through`, never back.
///
/// # Errors
///
/// `fleet.db` failures.
pub fn mark_read(
    db: &mut FleetDb,
    operator: &str,
    conversation: &Conversation,
    through: MessageId,
) -> Result<(), FleetError> {
    db.transaction(|tx| {
        tx.db().execute(MARK, params![operator, conversation.key(), through.0])?;
        Ok(())
    })
}

/// How many messages of `conversation` the operator has not read: those
/// after their cursor that they did not send.
///
/// # Errors
///
/// `fleet.db` failures.
pub fn unread_count(
    db: &FleetDb,
    operator: &str,
    conversation: &Conversation,
) -> Result<u64, FleetError> {
    let key = conversation.key();
    let n: i64 = db.db().query_row(UNREAD, params![key, operator], |r| r.get(0))?;
    Ok(u64::try_from(n).unwrap_or(0))
}
