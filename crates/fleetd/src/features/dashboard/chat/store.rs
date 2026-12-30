//! The chat pages' reads and writes of `fleet.db`: through the dashboard's
//! [`blocking`](super::super::blocking), which carries the request's
//! `ui::limits`, and `Fleet::write`, which wakes the streams.

use std::collections::HashMap;

use daffy_core::control::ErrorBody;
use daffy_core::fleet::chat::{
    self, AttachmentMeta, BlobHash, ChatCaller, Conversation, IdemKey, Message, MessageBody,
    MessageId, Place, RedactError, RoomError, RoomId, RoomRefused, SendError, Sender, StoredBody,
};
use daffy_core::fleet::{AgentName, FleetDb, FleetError, supervision};
use rusqlite::OptionalExtension;

use super::super::blocking;
use super::form::Upload;
use crate::Fleet;
use crate::features::chat::refuse;
use crate::fleet::error_body;

/// The most messages one feed shows.
pub(super) const PAGE: u32 = 100;

/// The metadata of a stored blob.
const META: &str = "SELECT name, mime, bytes FROM chat_blobs WHERE hash = ?1";

/// How many replies each thread root of a conversation has.
const REPLIES: &str = "SELECT thread_id, COUNT(*) FROM chat_messages
     WHERE conversation = ?1 AND thread_id IS NOT NULL
     GROUP BY thread_id";

/// `f` on a reader of `fleet.db`, off the async threads.
pub(super) async fn read<T: Send + 'static>(
    fleet: &Fleet,
    f: impl FnOnce(&FleetDb) -> Result<T, FleetError> + Send + 'static,
) -> Result<T, ErrorBody> {
    let fleet = fleet.clone();
    blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        f(&db).map_err(|e| error_body(&e))
    })
    .await
}

/// `f` on the one writer of `fleet.db`, off the async threads.
pub(super) async fn write<T: Send + 'static>(
    fleet: &Fleet,
    f: impl FnOnce(&mut FleetDb) -> Result<T, FleetError> + Send + 'static,
) -> Result<T, ErrorBody> {
    let fleet = fleet.clone();
    blocking(move || fleet.write(f).map_err(|e| error_body(&e))).await
}

/// The operator's unread messages across every conversation: each agent's
/// DM and each room (`fleetd/chat.md`, "`/chat/*` pages"), for the site
/// bar's `Chat (n)`.
pub(crate) fn unread_total(db: &FleetDb, operator: &str) -> Result<u64, FleetError> {
    let mut total = 0;
    for name in supervision::agents(db.db())? {
        if let Ok(agent) = AgentName::parse(&name) {
            total += chat::unread_count(db, operator, &Conversation::Dm(agent))?;
        }
    }
    for room in chat::list_rooms(db)? {
        total += chat::unread_count(db, operator, &Conversation::Room(room))?;
    }
    Ok(total)
}

/// Whether `agent` is one of the fleet's agents.
pub(super) fn known_agent(db: &FleetDb, agent: &AgentName) -> Result<bool, FleetError> {
    Ok(supervision::agents(db.db())?.iter().any(|name| name == agent.as_str()))
}

/// Whether room `room` exists.
pub(super) fn room_exists(db: &FleetDb, room: &RoomId) -> Result<bool, FleetError> {
    Ok(chat::list_rooms(db)?.contains(room))
}

/// `conv`'s top-level messages, oldest first.
pub(super) fn top_level(db: &FleetDb, conv: &Conversation) -> Result<Vec<Message>, FleetError> {
    let mut found = chat::list_messages(db, conv, None, None, PAGE)?;
    found.reverse();
    Ok(found)
}

/// The replies of thread `root` in `conv`, oldest first.
pub(super) fn replies(
    db: &FleetDb,
    conv: &Conversation,
    root: MessageId,
) -> Result<Vec<Message>, FleetError> {
    let mut found = chat::list_messages(db, conv, Some(root), None, PAGE)?;
    found.reverse();
    Ok(found)
}

/// A page's feed: `conv`'s top-level messages, or the thread `root`'s
/// root and replies.
pub(super) fn feed(
    db: &FleetDb,
    conv: &Conversation,
    root: Option<MessageId>,
) -> Result<Vec<Message>, FleetError> {
    let Some(root) = root else { return top_level(db, conv) };
    let mut out = Vec::new();
    if let Some(message) = chat::get_message(db, root)?
        && message.conversation == *conv
    {
        out.push(message);
    }
    out.extend(replies(db, conv, root)?);
    Ok(out)
}

/// How many replies each thread root of `conv` has, by message id.
pub(super) fn reply_counts(
    db: &FleetDb,
    conv: &Conversation,
) -> Result<HashMap<i64, u64>, FleetError> {
    let mut stmt = db.db().prepare_cached(REPLIES)?;
    let rows = stmt.query_map([conv.key()], |r| {
        let root: i64 = r.get(0)?;
        let count: i64 = r.get(1)?;
        Ok((root, u64::try_from(count).unwrap_or(0)))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        let (root, count) = row?;
        out.insert(root, count);
    }
    Ok(out)
}

/// The agents of `conv`: a room's members, or the DM's agent.
pub(super) fn agents_of(db: &FleetDb, conv: &Conversation) -> Result<Vec<AgentName>, FleetError> {
    match conv {
        Conversation::Dm(agent) => Ok(vec![agent.clone()]),
        Conversation::Room(room) => chat::room_members(db, room),
    }
}

/// The metadata of each stored blob `hashes` names, in order.
pub(super) fn metas(db: &FleetDb, hashes: &[BlobHash]) -> Result<Vec<AttachmentMeta>, FleetError> {
    let mut stmt = db.db().prepare_cached(META)?;
    let mut out = Vec::with_capacity(hashes.len());
    for hash in hashes {
        let row: Option<(String, String, i64)> = stmt
            .query_row([hash.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        if let Some((name, mime, bytes)) = row {
            out.push(AttachmentMeta {
                hash: hash.clone(),
                name,
                mime,
                bytes: u64::try_from(bytes).unwrap_or(0),
            });
        }
    }
    Ok(out)
}

/// The metadata of each message's attachments, in order: none for a
/// redacted message.
pub(super) fn metas_of(
    db: &FleetDb,
    messages: &[Message],
) -> Result<Vec<Vec<AttachmentMeta>>, FleetError> {
    let mut out = Vec::with_capacity(messages.len());
    for message in messages {
        let list = match &message.body {
            StoredBody::Live(body) => metas(db, &body.blobs)?,
            StoredBody::Redacted { .. } => Vec::new(),
        };
        out.push(list);
    }
    Ok(out)
}

/// The agents a message of `conv` by `sender` reached: a room's members or
/// the DM's agent, never the agent that wrote it.
pub(super) fn receivers(
    db: &FleetDb,
    conv: &Conversation,
    sender: &Sender,
) -> Result<Vec<AgentName>, FleetError> {
    let mut agents = agents_of(db, conv)?;
    if let Sender::Agent(own) = sender {
        agents.retain(|agent| agent != own);
    }
    Ok(agents)
}

/// Every member name of `members` is a fleet agent; else the first one
/// that is not.
pub(super) fn check_members(
    db: &FleetDb,
    members: &[String],
) -> Result<Result<(), RoomRefused>, FleetError> {
    let known = supervision::agents(db.db())?;
    for name in members {
        let ok = AgentName::parse(name).is_ok_and(|a| known.iter().any(|n| n == a.as_str()));
        if !ok {
            return Ok(Err(RoomRefused::UnknownAgent { name: name.clone() }));
        }
    }
    Ok(Ok(()))
}

/// `chat::create_room` after [`check_members`], in one write.
pub(super) fn create_room(
    db: &mut FleetDb,
    room: &RoomId,
    members: &[String],
    caller: &chat::ChatCaller,
    now: daffy_core::Timestamp,
) -> Result<Result<(), RoomError>, FleetError> {
    if let Err(e) = check_members(db, members)? {
        return Ok(Err(RoomError::Refused(e)));
    }
    Ok(chat::create_room(db, room, members, caller, now))
}

/// `chat::set_room_members` after [`check_members`], in one write.
pub(super) fn set_members(
    db: &mut FleetDb,
    room: &RoomId,
    members: &[String],
    caller: &chat::ChatCaller,
) -> Result<Result<(), RoomError>, FleetError> {
    if let Err(e) = check_members(db, members)? {
        return Ok(Err(RoomError::Refused(e)));
    }
    Ok(chat::set_room_members(db, room, members, caller))
}

/// Creates room `room` with `members` in one write.
pub(super) async fn new_room(
    fleet: &Fleet,
    room: &RoomId,
    members: &[String],
    caller: &ChatCaller,
    now: daffy_core::Timestamp,
) -> Result<Result<(), RoomError>, ErrorBody> {
    let (here, list, who) = (room.clone(), members.to_vec(), caller.clone());
    write(fleet, move |db| create_room(db, &here, &list, &who, now)).await
}

/// Replaces room `room`'s agents with `members` in one write.
pub(super) async fn save_members(
    fleet: &Fleet,
    room: &RoomId,
    members: &[String],
    caller: &ChatCaller,
) -> Result<Result<(), RoomError>, ErrorBody> {
    let (here, list, who) = (room.clone(), members.to_vec(), caller.clone());
    write(fleet, move |db| set_members(db, &here, &list, &who)).await
}

/// Stores each uploaded file as a blob, in one write, and gives their
/// hashes; a refusal leaves the files before it stored but unreferenced.
pub(super) async fn save_files(
    fleet: &Fleet,
    caller: &ChatCaller,
    files: &[Upload],
    now: daffy_core::Timestamp,
) -> Result<Result<Vec<BlobHash>, ErrorBody>, ErrorBody> {
    let (list, who) = (files.to_vec(), caller.clone());
    write(fleet, move |db| {
        let mut out = Vec::with_capacity(list.len());
        for file in &list {
            match chat::store_blob(db, &who, &file.name, &file.mime, &file.data, now) {
                Ok(meta) => out.push(meta.hash),
                Err(e) => return Ok(Err(refuse::attach_error(&e))),
            }
        }
        Ok(Ok(out))
    })
    .await
}

/// Posts `body` to `place` as `caller` with key `key`, in one write, and
/// wakes the agents it delivers to; a refusal is its body.
pub(super) async fn post_message(
    fleet: &Fleet,
    place: &Place,
    caller: &ChatCaller,
    body: &MessageBody,
    key: &IdemKey,
    now: daffy_core::Timestamp,
) -> Result<Result<MessageId, ErrorBody>, ErrorBody> {
    let (here, who, sent, idem) = (place.clone(), caller.clone(), body.clone(), key.clone());
    let done: Result<MessageId, ErrorBody> = write(fleet, move |db| {
        match chat::post(db, &here, &who, &sent, &idem, now) {
            Ok(id) => Ok(Ok(id)),
            Err(SendError::Refused(r)) => Ok(Err(refuse::send_refused(r))),
            Err(SendError::Db(e)) => Err(e),
        }
    })
    .await?;
    if done.is_ok() {
        crate::features::inbound::wake(fleet);
    }
    Ok(done)
}

/// Moves the operator's cursor for `conv` to `through`.
pub(super) async fn mark_read(
    fleet: &Fleet,
    operator: &str,
    conv: &Conversation,
    through: MessageId,
) -> Result<(), ErrorBody> {
    let (who, here) = (operator.to_owned(), conv.clone());
    write(fleet, move |db| chat::mark_read(db, &who, &here, through)).await
}

/// Redacts message `msg` as `caller` in one write; a refusal is its body.
pub(super) async fn redact(
    fleet: &Fleet,
    msg: MessageId,
    caller: &ChatCaller,
    now: daffy_core::Timestamp,
) -> Result<Result<(), ErrorBody>, ErrorBody> {
    let who = caller.clone();
    write(fleet, move |db| match chat::redact(db, msg, &who, now) {
        Ok(()) => Ok(Ok(())),
        Err(RedactError::Refused(r)) => Ok(Err(refuse::redact_refused(r))),
        Err(RedactError::Db(e)) => Err(e),
    })
    .await
}
