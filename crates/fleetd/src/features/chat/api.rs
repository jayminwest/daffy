//! The operator's HTTP chat API on port 8000 (`fleetd/chat.md`, "Callers and
//! routes"). Every request has passed `features::auth`, so a handler takes
//! [`Operator`], a write came from the dashboard's own origin, and a
//! read-only operator's write was refused before any handler.
//!
//! The `/chat/*` pages are the dashboard's (`daffy-e7d9a4`); these paths are
//! the JSON API a script, `daffy-tui` or a page's `dash.js` calls, and they
//! are host-agnostic: a place, a body and a key in, an id out.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::AgentName;
use daffy_core::fleet::auth::User;
use daffy_core::fleet::chat::{
    self, AttachmentMeta, BlobHash, ChatCaller, MessageId, RoomError, RoomId, RoomRefused,
    StoredBody,
};
use daffy_core::fleet::{FleetDb, FleetError};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

use super::wire::{self, MembersBody, OperatorBody, PageQuery, ReadBody, RedactBody, RoomBody};
use super::{Chat, refuse};
use crate::features::auth::Operator;

/// The metadata of one stored blob.
const META: &str = "SELECT name, mime, bytes FROM chat_blobs WHERE hash = ?1";

/// `POST /chat/send {to, text, msg_id, blobs}`: an operator's message, and
/// the deliveries of its conversation. `{id, conv}`.
pub(super) async fn send(
    State(chat): State<Chat>,
    Operator(user): Operator,
    Json(body): Json<OperatorBody>,
) -> Response {
    match post(&chat, &user, &body).await {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => refuse::body(&e),
    }
}

/// The post of an operator's send.
async fn post(chat: &Chat, user: &User, body: &OperatorBody) -> Result<Value, ErrorBody> {
    let place = chat.place(&body.to).await?;
    let key = wire::key(body.msg_id.as_deref())?;
    let message = chat::MessageBody { text: body.text.clone(), blobs: wire::hashes(&body.blobs)? };
    chat.target(&place, None).await?;
    let caller = ChatCaller::Operator { id: user.id.clone(), read_only: user.read_only };
    let id = chat.post(&place, &caller, &message, &key).await?;
    Ok(json!({"id": id, "conv": place.conversation.key()}))
}

/// `GET /chat/api/rooms`: every room and its member agents.
pub(super) async fn rooms(State(chat): State<Chat>) -> Response {
    let listed = chat
        .read(|db| {
            let mut rooms = Vec::new();
            for room in chat::list_rooms(db)? {
                let members = chat::room_members(db, &room)?;
                let names: Vec<&str> = members.iter().map(AgentName::as_str).collect();
                rooms.push(json!({"room": room.as_str(), "members": names}));
            }
            Ok(json!({"rooms": rooms}))
        })
        .await;
    match listed {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => refuse::body(&e),
    }
}

/// `POST /chat/api/rooms {slug, members}`: creates a room, its agents at
/// once.
pub(super) async fn create(
    State(chat): State<Chat>,
    Operator(user): Operator,
    Json(body): Json<RoomBody>,
) -> Response {
    let slug = match RoomId::parse(&body.slug) {
        Ok(slug) => slug,
        Err(e) => return refuse::body(&refuse::room_refused(&e)),
    };
    let caller = ChatCaller::Operator { id: user.id.clone(), read_only: user.read_only };
    let (mine, members) = (slug.clone(), body.members.clone());
    let now = chat.now();
    let made = chat
        .write(move |db| {
            if let Err(e) = check_members(db, &members)? {
                return Ok(Err(e));
            }
            Ok(chat::create_room(db, &mine, &members, &caller, now))
        })
        .await;
    match made {
        Ok(Ok(())) => Json(json!({"room": slug.as_str(), "members": body.members})).into_response(),
        Ok(Err(e)) => refuse::body(&refuse::room_error(&e)),
        Err(e) => refuse::body(&e),
    }
}

/// `POST /chat/api/rooms/<room>/members {members}`: replaces a room's
/// agents. A removed agent loses the room as an address and gets no new
/// delivery.
pub(super) async fn members(
    State(chat): State<Chat>,
    Operator(user): Operator,
    Path(room): Path<String>,
    Json(body): Json<MembersBody>,
) -> Response {
    let room = match RoomId::parse(&room) {
        Ok(room) => room,
        Err(e) => return refuse::body(&refuse::room_refused(&e)),
    };
    let caller = ChatCaller::Operator { id: user.id.clone(), read_only: user.read_only };
    let (here, list) = (room.clone(), body.members.clone());
    let changed = chat
        .write(move |db| {
            if let Err(e) = check_members(db, &list)? {
                return Ok(Err(e));
            }
            Ok(chat::set_room_members(db, &here, &list, &caller))
        })
        .await;
    match changed {
        Ok(Ok(())) => Json(json!({"room": room.as_str(), "members": body.members})).into_response(),
        Ok(Err(e)) => refuse::body(&refuse::room_error(&e)),
        Err(e) => refuse::body(&e),
    }
}

/// Verifies every name in `members` is a registered agent in `agents`.
fn check_members(db: &FleetDb, members: &[String]) -> Result<Result<(), RoomError>, FleetError> {
    for name in members {
        let Ok(agent) = AgentName::parse(name) else {
            return Ok(Err(RoomRefused::UnknownAgent { name: name.clone() }.into()));
        };
        if !super::is_agent(db, &agent)? {
            return Ok(Err(RoomRefused::UnknownAgent { name: name.clone() }.into()));
        }
    }
    Ok(Ok(()))
}

/// `GET /chat/api/messages?conv=&thread=&before=&limit=`: one page of a
/// conversation, newest last.
pub(super) async fn messages(State(chat): State<Chat>, Query(query): Query<PageQuery>) -> Response {
    let Some(conv) = wire::conversation(&query.conv) else {
        return refuse::body(&refuse::invalid_place(&query.conv));
    };
    let limit = query.limit.unwrap_or(super::PAGE).min(super::PAGE);
    let (thread, before) = (query.thread.map(MessageId), query.before.map(MessageId));
    let key = conv.key();
    let listed = chat
        .read(move |db| {
            let mut found = chat::list_messages(db, &conv, thread, before, limit)?;
            found.reverse();
            let mut out = Vec::with_capacity(found.len());
            for message in &found {
                let blobs = match &message.body {
                    StoredBody::Live(body) => metas(db, &body.blobs)?,
                    StoredBody::Redacted { .. } => Vec::new(),
                };
                out.push(wire::message(message, &blobs));
            }
            Ok(json!({"conv": key, "messages": out}))
        })
        .await;
    match listed {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => refuse::body(&e),
    }
}

/// `POST /chat/api/read {conv, through}`: advances the operator's cursor,
/// and answers what is still unread.
pub(super) async fn read(
    State(chat): State<Chat>,
    Operator(user): Operator,
    Json(body): Json<ReadBody>,
) -> Response {
    let Some(conv) = wire::conversation(&body.conv) else {
        return refuse::body(&refuse::invalid_place(&body.conv));
    };
    let (who, here) = (user.id.clone(), conv.clone());
    let through = MessageId(body.through);
    let marked = chat.write(move |db| chat::mark_read(db, &who, &here, through)).await;
    if let Err(e) = marked {
        return refuse::body(&e);
    }
    let unread = chat.unread(&user.id, &conv).await.unwrap_or(0);
    Json(json!({"conv": conv.key(), "through": through, "unread": unread})).into_response()
}

/// `POST /chat/api/redact {msg}`: clears a message's text and its blobs,
/// and says which agents still hold it (O16).
pub(super) async fn redact(
    State(chat): State<Chat>,
    Operator(user): Operator,
    Json(body): Json<RedactBody>,
) -> Response {
    let caller = ChatCaller::Operator { id: user.id.clone(), read_only: user.read_only };
    match redact_message(&chat, MessageId(body.msg), &caller).await {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => refuse::body(&e),
    }
}

/// Redacts message `id` as `caller`, and gives the reminder `fleetd/chat.md`
/// asks for: `fleet.db` is not the only copy (O16).
pub(super) async fn redact_message(
    chat: &Chat,
    id: MessageId,
    caller: &ChatCaller,
) -> Result<Value, ErrorBody> {
    let found = chat.read(move |db| chat::get_message(db, id)).await?;
    let Some(message) = found else { return Err(refuse::no_message(id)) };
    let (conv, sender) = (message.conversation, message.sender);
    let now = chat.now();
    let who = caller.clone();
    let done = chat.write(move |db| Ok(chat::redact(db, id, &who, now))).await?;
    if let Err(e) = done {
        return Err(refuse::redact_error(&e));
    }
    let agents = chat.receivers(&conv, &sender).await?;
    Ok(json!({"msg": id, "redacted": true, "reminder": reminder(id, &agents)}))
}

/// The reminder of a redaction: `fleet.db` is not the only copy (O16).
pub(crate) fn reminder(id: MessageId, agents: &[AgentName]) -> String {
    if agents.is_empty() {
        return format!("redacted {id} in fleet.db. No agent had received it.");
    }
    format!(
        "redacted {id} in fleet.db. Each agent that received it still has it in its log: \
         run daffy purge on {}.",
        refuse::agents(agents)
    )
}

/// The metadata of each stored blob `hashes` names.
fn metas(db: &FleetDb, hashes: &[BlobHash]) -> Result<Vec<AttachmentMeta>, FleetError> {
    let mut stmt = db.db().prepare_cached(META)?;
    let mut out = Vec::with_capacity(hashes.len());
    for hash in hashes {
        let row: Option<(String, String, i64)> = stmt
            .query_row([hash.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        if let Some((name, mime, bytes)) = row {
            let bytes = u64::try_from(bytes).unwrap_or(0);
            out.push(AttachmentMeta { hash: hash.clone(), name, mime, bytes });
        }
    }
    Ok(out)
}
