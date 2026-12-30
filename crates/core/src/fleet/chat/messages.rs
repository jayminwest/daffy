//! The messages (`chat_messages`): one transaction that stores a message and
//! queues the `inbound` rows [`route`](super::route) gives, the reads the web
//! UI makes, and the check that a retried send committed once (O22).

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};

use super::policy::{
    AttachRefused, AttachmentMeta, ChatCaller, MessageBody, SendRefused, StoredBody,
    check_attachments, may_post,
};
use super::route::{Delivery, RoomContext, Sender, mentions, route};
use super::types::{BlobHash, Conversation, IdemKey, MessageId, Place};
use super::{FAMILY, blobs, rooms};
use crate::Timestamp;
use crate::fleet::{AgentName, FleetDb, FleetError, inbound};

/// The columns every message read decodes.
const COLUMNS: &str = "id, conversation, thread_id, sender_kind, sender_id, body, blobs_json, \
                       created_at, redacted_by, redacted_at";

/// A conversation's messages: its top level when the thread is `NULL`, else
/// that thread's replies, newest first and below `before`.
const MESSAGES: &str = "WHERE conversation = ?1
       AND ((?2 IS NULL AND thread_id IS NULL) OR thread_id = ?2)
       AND (?3 IS NULL OR id < ?3)
     ORDER BY id DESC LIMIT ?4";

/// One message by its id.
const ONE: &str = "WHERE id = ?1";

/// The `chat_messages` row of a send's key.
const POSTED: &str = "SELECT id FROM chat_messages WHERE idem_key = ?1";

/// A thread root: its conversation and whether it is top level itself.
const ROOT: &str = "SELECT conversation, thread_id FROM chat_messages WHERE id = ?1";

/// Whether an agent wrote the root of a thread or a reply in it.
const IN_THREAD: &str = "SELECT 1 FROM chat_messages
     WHERE conversation = ?1 AND (id = ?2 OR thread_id = ?2)
       AND sender_kind = 'agent' AND sender_id = ?3";

/// The insert of one message.
const INSERT: &str = "INSERT INTO chat_messages
       (conversation, thread_id, sender_kind, sender_id, body, blobs_json, idem_key, created_at)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)";

/// Why a send did not happen.
#[derive(Debug, thiserror::Error)]
pub enum SendError {
    /// Chat refuses it.
    #[error(transparent)]
    Refused(#[from] SendRefused),
    /// `fleet.db` failed; the message and its queue rows are not there.
    #[error(transparent)]
    Db(#[from] FleetError),
}

/// What a [`post`] transaction decided: a refusal leaves it as a value, so
/// the transaction is not rolled back for a send that never started.
enum Done {
    Posted(MessageId),
    Refused(SendRefused),
}

impl Done {
    fn result(self) -> Result<MessageId, SendError> {
        match self {
            Self::Posted(id) => Ok(id),
            Self::Refused(e) => Err(e.into()),
        }
    }
}

/// One message as `chat_messages` holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub id: MessageId,
    pub conversation: Conversation,
    /// The thread it is in, as its root's id.
    pub thread: Option<MessageId>,
    pub sender: Sender,
    pub body: StoredBody,
    pub created_at: Timestamp,
}

/// Posts `body` to `place` as `caller`, in one transaction that stores the
/// message and queues one `inbound` row per [`Delivery`] of
/// [`route`](super::route). A retry of `key` returns the first message's id
/// and queues nothing (O22).
///
/// # Errors
///
/// [`SendRefused`] for a message or a place chat does not take, and
/// `fleet.db` failures, which store and queue nothing.
pub fn post(
    db: &mut FleetDb,
    place: &Place,
    caller: &ChatCaller,
    body: &MessageBody,
    key: &IdemKey,
    now: Timestamp,
) -> Result<MessageId, SendError> {
    let sender = may_post(caller)?;
    if let Some(id) = posted(db.db(), key)? {
        return Ok(id);
    }
    check_body(body)?;
    let attachments = attachments(db.db(), &body.blobs)?;
    let done = db.transaction(|tx| {
        if let Some(id) = posted(tx.db(), key)? {
            return Ok(Done::Posted(id));
        }
        let Some(deliveries) = plan(tx.db(), place, &sender, &body.text)? else {
            return Ok(Done::Refused(SendRefused::UnknownTarget));
        };
        let id = insert_message(tx.db(), place, &sender, body, key, now)?;
        let payload = item(id, place, &sender, body, &attachments, now);
        queue(tx.db(), &payload, &deliveries, now)?;
        Ok(Done::Posted(id))
    })?;
    done.result()
}

/// The message of `key`, if the key committed (O22).
///
/// # Errors
///
/// `fleet.db` failures.
pub fn posted_message(db: &FleetDb, key: &IdemKey) -> Result<Option<MessageId>, FleetError> {
    posted(db.db(), key)
}

/// Whether `key` already committed: the send's idempotency check (O22).
///
/// # Errors
///
/// `fleet.db` failures.
pub fn verify(db: &FleetDb, key: &IdemKey) -> Result<bool, FleetError> {
    Ok(posted_message(db, key)?.is_some())
}

/// `conversation`'s newest `limit` messages: its top level when `thread` is
/// `None`, else that thread's replies; only ids below `before`.
///
/// # Errors
///
/// `fleet.db` failures, and a row whose keys do not parse.
pub fn list_messages(
    db: &FleetDb,
    conversation: &Conversation,
    thread: Option<MessageId>,
    before: Option<MessageId>,
    limit: u32,
) -> Result<Vec<Message>, FleetError> {
    let mut stmt = db.db().prepare_cached(&select(MESSAGES))?;
    let key = conversation.key();
    let thread = thread.map(|root| root.0);
    let before = before.map(|id| id.0);
    let rows = stmt.query_map(params![key, thread, before, limit], decode)?;
    let mut messages = Vec::new();
    for row in rows {
        messages.push(row?.message()?);
    }
    Ok(messages)
}

/// Message `id`, if it is there.
///
/// # Errors
///
/// `fleet.db` failures, and a row whose keys do not parse.
pub fn get_message(db: &FleetDb, id: MessageId) -> Result<Option<Message>, FleetError> {
    let mut stmt = db.db().prepare_cached(&select(ONE))?;
    let mut rows = stmt.query_map([id.0], decode)?;
    let Some(row) = rows.next() else { return Ok(None) };
    Ok(Some(row?.message()?))
}

/// The text and attachments of a message, or the refusal of one.
fn check_body(body: &MessageBody) -> Result<(), SendRefused> {
    if body.is_empty() {
        return Err(SendRefused::Empty);
    }
    if body.is_too_long() {
        return Err(SendRefused::TooLong);
    }
    Ok(())
}

/// The metadata of every blob `hashes` names, against the limits: a hash
/// that is not in `chat_blobs` is an attachment that never arrived.
fn attachments(db: &Connection, hashes: &[BlobHash]) -> Result<Vec<AttachmentMeta>, SendError> {
    let mut list = Vec::with_capacity(hashes.len());
    for hash in hashes {
        let Some(meta) = blobs::meta(db, hash)? else {
            return Err(SendRefused::AttachmentRefused(AttachRefused::MissingOrUnreadable).into());
        };
        list.push(meta);
    }
    let sizes: Vec<u64> = list.iter().map(|m| m.bytes).collect();
    check_attachments(&sizes).map_err(SendRefused::AttachmentRefused)?;
    Ok(list)
}

/// The deliveries of `place`, or `None` when it is not there: an unknown
/// room, or a thread root that is not a top-level message of the same
/// conversation.
fn plan(
    db: &Connection,
    place: &Place,
    sender: &Sender,
    text: &str,
) -> Result<Option<Vec<Delivery>>, FleetError> {
    let room = place.conversation.room_id();
    if let Some(room) = room
        && !rooms::room_exists(db, room)?
    {
        return Ok(None);
    }
    if let Some(thread_root) = place.thread
        && !is_thread_root(db, place, thread_root)?
    {
        return Ok(None);
    }
    let Some(room) = room else { return Ok(Some(route(place, sender, &[]))) };
    let members = rooms::members(db, room)?;
    let found = mentions(text, &members);
    let mut contexts = Vec::with_capacity(members.len());
    for agent in &members {
        let in_thread = match place.thread {
            Some(thread_root) => participated(db, place, thread_root, agent)?,
            None => false,
        };
        contexts.push(RoomContext {
            agent,
            mentioned: found.agents.contains(agent),
            broadcast: found.broadcast,
            in_thread,
        });
    }
    Ok(Some(route(place, sender, &contexts)))
}

/// Whether `root` is a top-level message of `place`'s conversation: a thread
/// has one level, so a reply is never a thread's root.
fn is_thread_root(db: &Connection, place: &Place, root: MessageId) -> Result<bool, FleetError> {
    let row: Option<(String, Option<i64>)> =
        db.query_row(ROOT, [root.0], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let Some((conversation, thread)) = row else { return Ok(false) };
    Ok(conversation == place.conversation.key() && thread.is_none())
}

/// Whether `agent` wrote the root of the thread `root` or a reply in it.
fn participated(
    db: &Connection,
    place: &Place,
    root: MessageId,
    agent: &AgentName,
) -> Result<bool, FleetError> {
    let key = place.conversation.key();
    let found: Option<i64> =
        db.query_row(IN_THREAD, params![key, root.0, agent.as_str()], |r| r.get(0)).optional()?;
    Ok(found.is_some())
}

/// Stores the message row and gives its id.
fn insert_message(
    db: &Connection,
    place: &Place,
    sender: &Sender,
    body: &MessageBody,
    key: &IdemKey,
    now: Timestamp,
) -> Result<MessageId, FleetError> {
    let (kind, id) = sender.parts();
    let blobs = serde_json::to_string(&body.blobs)?;
    let thread = place.thread.map(|root| root.0);
    db.execute(
        INSERT,
        params![
            place.conversation.key(),
            thread,
            kind,
            id,
            body.text,
            blobs,
            key.as_str(),
            now.as_millis(),
        ],
    )?;
    Ok(MessageId(db.last_insert_rowid()))
}

/// The `inbound` item every delivery shares, without its `addressed` and
/// `wake`: those are the delivery's.
fn item(
    id: MessageId,
    place: &Place,
    sender: &Sender,
    body: &MessageBody,
    attachments: &[AttachmentMeta],
    now: Timestamp,
) -> Value {
    json!({
        "kind": "chat",
        "message_id": id,
        "conversation": place.conversation.key(),
        "thread_id": place.thread,
        "sender": sender.as_str(),
        "text": body.text,
        "attachments": attachments,
        "created_at": now.as_millis(),
    })
}

/// Queues `item` for each delivery's agent, in the transaction that stored
/// the message.
fn queue(
    db: &Connection,
    item: &Value,
    deliveries: &[Delivery],
    now: Timestamp,
) -> Result<(), FleetError> {
    for delivery in deliveries {
        let mut item = item.clone();
        item["addressed"] = json!(delivery.addressed.as_str());
        item["wake"] = json!(delivery.wake.as_str());
        inbound::enqueue(db, delivery.agent.as_str(), FAMILY, &item, now)?;
    }
    Ok(())
}

/// The message of `key`, if the key committed.
fn posted(db: &Connection, key: &IdemKey) -> Result<Option<MessageId>, FleetError> {
    let id: Option<i64> = db.query_row(POSTED, [key.as_str()], |r| r.get(0)).optional()?;
    Ok(id.map(MessageId))
}

/// The read of one message shape.
fn select(clause: &str) -> String {
    format!("SELECT {COLUMNS} FROM chat_messages {clause}")
}

/// One `chat_messages` row, before its keys are parsed.
struct Raw {
    id: i64,
    conversation: String,
    thread: Option<i64>,
    sender_kind: String,
    sender_id: String,
    body: Option<String>,
    blobs: String,
    created_at: i64,
    redacted_by: Option<String>,
    redacted_at: Option<i64>,
}

impl Raw {
    /// The message, or a storage error naming the row's key that does not
    /// parse.
    fn message(self) -> Result<Message, FleetError> {
        let Self {
            id,
            conversation,
            thread,
            sender_kind,
            sender_id,
            body,
            blobs,
            created_at,
            redacted_by: author,
            redacted_at: when,
        } = self;
        let conversation =
            Conversation::parse(&conversation).ok_or_else(|| bad(id, &conversation))?;
        let sender = Sender::parse(&sender_kind, &sender_id)
            .ok_or_else(|| bad(id, &format!("{sender_kind}:{sender_id}")))?;
        let body = match when {
            Some(at) => {
                let by = author.unwrap_or_default();
                StoredBody::Redacted { by, at: Timestamp(at) }
            }
            None => StoredBody::Live(MessageBody {
                text: body.unwrap_or_default(),
                blobs: hashes(id, &blobs)?,
            }),
        };
        Ok(Message {
            id: MessageId(id),
            conversation,
            thread: thread.map(MessageId),
            sender,
            body,
            created_at: Timestamp(created_at),
        })
    }
}

/// The row's columns.
fn decode(r: &Row<'_>) -> rusqlite::Result<Raw> {
    Ok(Raw {
        id: r.get(0)?,
        conversation: r.get(1)?,
        thread: r.get(2)?,
        sender_kind: r.get(3)?,
        sender_id: r.get(4)?,
        body: r.get(5)?,
        blobs: r.get(6)?,
        created_at: r.get(7)?,
        redacted_by: r.get(8)?,
        redacted_at: r.get(9)?,
    })
}

/// The hashes of a message's `blobs_json`.
fn hashes(id: i64, json: &str) -> Result<Vec<BlobHash>, FleetError> {
    let raw: Vec<String> = serde_json::from_str(json)?;
    raw.iter().map(|hash| BlobHash::parse(hash).ok_or_else(|| bad(id, hash))).collect()
}

/// The storage error of a row whose key does not parse.
fn bad(id: i64, value: &str) -> FleetError {
    FleetError::Storage { detail: format!("chat message {id}: bad key {value:?}") }
}
