//! The `/chat/*` posts (`fleetd/chat.md`, "Callers and routes";
//! `fleetd/dashboard.md`, "Actions"): a message in a DM, a room or a
//! thread, a new room and its members, a read cursor and a redaction.
//! Each answers 303 to its page on success, 409 with the page and the
//! error box on a refusal, and the 404 page when its target is not there.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::AgentName;
use daffy_core::fleet::auth::User;
use daffy_core::fleet::chat::{
    self, ChatCaller, Conversation, MessageBody, MessageId, Place, RedactRefused, RoomId,
    SendRefused,
};
use daffy_core::fleet::{FleetDb, FleetError};

use super::form::Posted;
use super::pages::{self, Kept};
use super::store;
use crate::features::auth::Operator;
use crate::features::chat::{refuse, wire};
use crate::features::dashboard::post::{is_local, refused, see_other};
use crate::features::dashboard::{Dash, error_box, not_found};

/// `POST /chat/rooms`: creates room `slug` with the checked members.
pub(super) async fn create_room(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let posted = match super::form::parse(&headers, &body) {
        Ok(posted) => posted,
        Err(e) => return chat_conflict(&d, &user, &headers, "/chat", "Create a room", &e).await,
    };
    let slug = match RoomId::parse(posted.trimmed("slug")) {
        Ok(slug) => slug,
        Err(e) => {
            let e = refuse::room_refused(&e);
            return chat_conflict(&d, &user, &headers, "/chat", "Create a room", &e).await;
        }
    };
    let caller = ChatCaller::Operator { id: user.id.clone(), read_only: user.read_only };
    let members = posted.all("members");
    let now = d.fleet.clock().now();
    let made = store::new_room(&d.fleet, &slug, &members, &caller, now).await;
    match made {
        Ok(Ok(())) => see_other(&format!("/chat/rooms/{}", slug.as_str())),
        Ok(Err(e)) => {
            let e = refuse::room_error(&e);
            chat_conflict(&d, &user, &headers, "/chat", "Create a room", &e).await
        }
        Err(e) => d.failed(&user, &headers, "/chat", &e).await,
    }
}

/// `POST /chat/dm/<agent>`: the operator's message in a DM.
pub(super) async fn dm(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(agent): Path<String>,
    body: Bytes,
) -> Response {
    let path = uri.path().to_owned();
    let Ok(name) = AgentName::parse(&agent) else {
        return not_found(&d.fleet, &user, &headers, &uri).await;
    };
    let posted = match super::form::parse(&headers, &body) {
        Ok(posted) => posted,
        Err(e) => {
            let kept = Kept::default();
            return dm_conflict(&d, &user, &headers, &name, &path, &e, &kept).await;
        }
    };
    let place = Place::top(Conversation::Dm(name.clone()));
    match submit(&d, &user, &place, &posted).await {
        Ok(Some(Ok(_))) => see_other(&path),
        Ok(Some(Err(e))) => {
            let kept = kept_of(&posted);
            dm_conflict(&d, &user, &headers, &name, &path, &e, &kept).await
        }
        Ok(None) => {
            let what = format!("there is no agent {}.", name.as_str());
            pages::missing(&d, &user, &headers, &path, &what).await
        }
        Err(e) => d.failed(&user, &headers, &path, &e).await,
    }
}

/// `POST /chat/rooms/<room>`: the operator's message at a room's top level.
pub(super) async fn room(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(room): Path<String>,
    body: Bytes,
) -> Response {
    let path = uri.path().to_owned();
    let Ok(slug) = RoomId::parse(&room) else {
        let what = format!("there is no room {room}.");
        return pages::missing(&d, &user, &headers, &path, &what).await;
    };
    let posted = match super::form::parse(&headers, &body) {
        Ok(posted) => posted,
        Err(e) => {
            let kept = Kept::default();
            return room_conflict(&d, &user, &headers, &slug, &path, &e, &kept).await;
        }
    };
    let place = Place::top(Conversation::Room(slug.clone()));
    match submit(&d, &user, &place, &posted).await {
        Ok(Some(Ok(_))) => see_other(&path),
        Ok(Some(Err(e))) => {
            let kept = kept_of(&posted);
            room_conflict(&d, &user, &headers, &slug, &path, &e, &kept).await
        }
        Ok(None) => {
            let what = format!("there is no room {}.", slug.as_str());
            pages::missing(&d, &user, &headers, &path, &what).await
        }
        Err(e) => d.failed(&user, &headers, &path, &e).await,
    }
}

/// `POST /chat/rooms/<room>/<thread>`: the operator's reply in a thread.
pub(super) async fn reply(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path((room, thread)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let path = uri.path().to_owned();
    let (Ok(slug), Ok(top_id)) = (RoomId::parse(&room), thread.parse::<i64>()) else {
        let what = format!("there is no thread {thread} in #{room}.");
        return pages::missing(&d, &user, &headers, &path, &what).await;
    };
    let posted = match super::form::parse(&headers, &body) {
        Ok(posted) => posted,
        Err(e) => {
            let kept = Kept::default();
            return thread_conflict(&d, &user, &headers, (&slug, top_id), &path, &e, &kept).await;
        }
    };
    let place = Place::in_thread(Conversation::Room(slug.clone()), MessageId(top_id));
    match submit(&d, &user, &place, &posted).await {
        Ok(Some(Ok(_))) => see_other(&path),
        Ok(Some(Err(e))) => {
            let kept = kept_of(&posted);
            thread_conflict(&d, &user, &headers, (&slug, top_id), &path, &e, &kept).await
        }
        Ok(None) => {
            let what = format!("there is no thread {top_id} in #{}.", slug.as_str());
            pages::missing(&d, &user, &headers, &path, &what).await
        }
        Err(e) => d.failed(&user, &headers, &path, &e).await,
    }
}

/// `POST /chat/rooms/<room>/members`: replaces a room's agents.
pub(super) async fn members(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(room): Path<String>,
    body: Bytes,
) -> Response {
    let path = uri.path().to_owned();
    let Ok(slug) = RoomId::parse(&room) else {
        let what = format!("there is no room {room}.");
        return pages::missing(&d, &user, &headers, &path, &what).await;
    };
    let page = format!("/chat/rooms/{}", slug.as_str());
    let posted = match super::form::parse(&headers, &body) {
        Ok(posted) => posted,
        Err(e) => {
            let kept = Kept::default();
            return room_conflict(&d, &user, &headers, &slug, &page, &e, &kept).await;
        }
    };
    let caller = ChatCaller::Operator { id: user.id.clone(), read_only: user.read_only };
    let list = posted.all("members");
    let changed = store::save_members(&d.fleet, &slug, &list, &caller).await;
    match changed {
        Ok(Ok(())) => see_other(&page),
        Ok(Err(e)) => {
            let e = refuse::room_error(&e);
            let kept = Kept::default();
            room_conflict(&d, &user, &headers, &slug, &page, &e, &kept).await
        }
        Err(e) => d.failed(&user, &headers, &path, &e).await,
    }
}

/// `POST /chat/dm/<agent>/read`: advances the operator's cursor in a DM.
pub(super) async fn read_dm(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(agent): Path<String>,
    body: Bytes,
) -> Response {
    let Ok(name) = AgentName::parse(&agent) else {
        return not_found(&d.fleet, &user, &headers, &uri).await;
    };
    let default = format!("/chat/dm/{agent}");
    let posted = super::form::parse(&headers, &body).unwrap_or_default();
    read(&d, &user, &headers, uri.path(), &posted, Conversation::Dm(name), &default).await
}

/// `POST /chat/rooms/<room>/read`: advances the operator's cursor in a room.
pub(super) async fn read_room(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(room): Path<String>,
    body: Bytes,
) -> Response {
    let path = uri.path().to_owned();
    let Ok(slug) = RoomId::parse(&room) else {
        let what = format!("there is no room {room}.");
        return pages::missing(&d, &user, &headers, &path, &what).await;
    };
    let default = format!("/chat/rooms/{room}");
    let posted = super::form::parse(&headers, &body).unwrap_or_default();
    read(&d, &user, &headers, &path, &posted, Conversation::Room(slug), &default).await
}

/// `POST /chat/messages/<id>/redact`: clears a message in place (O16).
pub(super) async fn redact(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let path = uri.path().to_owned();
    let posted = super::form::parse(&headers, &body).unwrap_or_default();
    let back = pages::back_or_chat(posted.trimmed("back"));
    let Ok(id) = id.parse::<i64>() else {
        let e = refuse::redact_refused(RedactRefused::UnknownMessage);
        return chat_conflict(&d, &user, &headers, &back, "Redact message", &e).await;
    };
    let msg = MessageId(id);
    let found = match store::read(&d.fleet, move |db| chat::get_message(db, msg)).await {
        Ok(found) => found,
        Err(e) => return d.failed(&user, &headers, &path, &e).await,
    };
    if found.is_none() {
        let e = refuse::redact_refused(RedactRefused::UnknownMessage);
        return chat_conflict(&d, &user, &headers, &back, "Redact message", &e).await;
    }
    let caller = ChatCaller::Operator { id: user.id.clone(), read_only: user.read_only };
    let now = d.fleet.clock().now();
    match store::redact(&d.fleet, msg, &caller, now).await {
        Ok(Ok(())) => see_other(&back),
        Ok(Err(e)) => chat_conflict(&d, &user, &headers, &back, "Redact message", &e).await,
        Err(e) => d.failed(&user, &headers, &path, &e).await,
    }
}

/// The posted message of `place`: `Ok(None)` when the target is not there,
/// `Ok(Some(Ok(id)))` when it committed, `Ok(Some(Err(e)))` on a refusal.
async fn submit(
    d: &Dash,
    user: &User,
    place: &Place,
    posted: &Posted,
) -> Result<Option<Result<MessageId, ErrorBody>>, ErrorBody> {
    let text = posted.field("text").to_owned();
    let msg_id = posted.trimmed("msg_id").to_owned();
    let mut blobs = match wire::hashes(&posted.all("blob")) {
        Ok(hashes) => hashes,
        Err(e) => return Ok(Some(Err(e))),
    };
    let sizes: Vec<u64> =
        posted.files.iter().map(|f| u64::try_from(f.data.len()).unwrap_or(u64::MAX)).collect();
    if blobs.len() + sizes.len() > chat::MAX_ATTACHMENTS {
        return Ok(Some(Err(refuse::attach_refused(chat::AttachRefused::TooManyFiles))));
    }
    if let Err(e) = chat::check_attachments(&sizes) {
        return Ok(Some(Err(refuse::attach_refused(e))));
    }
    if text.trim().is_empty() && sizes.is_empty() && blobs.is_empty() {
        return Ok(Some(Err(refuse::send_refused(SendRefused::Empty))));
    }
    if text.len() > chat::MAX_TEXT_BYTES {
        return Ok(Some(Err(refuse::send_refused(SendRefused::TooLong))));
    }
    let target = place.clone();
    if !store::read(&d.fleet, move |db| target_exists(db, &target)).await? {
        return Ok(None);
    }
    let caller = ChatCaller::Operator { id: user.id.clone(), read_only: user.read_only };
    let now = d.fleet.clock().now();
    if !posted.files.is_empty() {
        match store::save_files(&d.fleet, &caller, &posted.files, now).await? {
            Ok(extra) => blobs.extend(extra),
            Err(e) => return Ok(Some(Err(e))),
        }
    }
    let body = MessageBody { text, blobs };
    let key = match wire::key(Some(&msg_id)) {
        Ok(key) => key,
        Err(e) => return Ok(Some(Err(e))),
    };
    Ok(Some(store::post_message(&d.fleet, place, &caller, &body, &key, now).await?))
}

/// Whether `place` is there: a known agent for a DM, a room that exists,
/// and a thread whose root is a top-level message of the room.
fn target_exists(db: &FleetDb, place: &Place) -> Result<bool, FleetError> {
    match &place.conversation {
        Conversation::Dm(agent) => store::known_agent(db, agent),
        Conversation::Room(room) => {
            if !store::room_exists(db, room)? {
                return Ok(false);
            }
            let Some(top_id) = place.thread else { return Ok(true) };
            let Some(top) = chat::get_message(db, top_id)? else { return Ok(false) };
            Ok(top.conversation == place.conversation && top.thread.is_none())
        }
    }
}

/// `POST .../read`: moves the cursor to the posted `through`, then 303 to
/// `back` (a path of this origin) or `default`.
async fn read(
    d: &Dash,
    user: &User,
    headers: &HeaderMap,
    path: &str,
    posted: &Posted,
    conv: Conversation,
    default: &str,
) -> Response {
    let target = Place::top(conv.clone());
    match store::read(&d.fleet, move |db| target_exists(db, &target)).await {
        Ok(true) => {}
        Ok(false) => {
            let what = match &conv {
                Conversation::Dm(agent) => format!("there is no agent {}.", agent.as_str()),
                Conversation::Room(room) => format!("there is no room {}.", room.as_str()),
            };
            return pages::missing(d, user, headers, path, &what).await;
        }
        Err(e) => return d.failed(user, headers, path, &e).await,
    }
    let through = MessageId(posted.trimmed("through").parse::<i64>().unwrap_or(0));
    let marked = store::mark_read(&d.fleet, &user.id, &conv, through).await;
    if let Err(e) = marked {
        return d.failed(user, headers, path, &e).await;
    }
    let back = posted.trimmed("back");
    let to = if is_local(back) { back } else { default };
    see_other(to)
}

/// The kept composer of a refused post: its `msg_id`, text and hashes, so
/// a retry posts the message once (O22).
fn kept_of(posted: &Posted) -> Kept {
    Kept {
        msg_id: posted.trimmed("msg_id").to_owned(),
        text: posted.field("text").to_owned(),
        blobs: posted.all("blob"),
    }
}

/// A refused DM post: the DM page with the error box and the kept text.
async fn dm_conflict(
    d: &Dash,
    user: &User,
    headers: &HeaderMap,
    name: &AgentName,
    path: &str,
    e: &ErrorBody,
    kept: &Kept,
) -> Response {
    let title = format!("Chat with {}", name.as_str());
    match pages::dm_main(d, user, name, Some((e, kept))).await {
        Ok(Some(main)) => d.page(user, headers, path, StatusCode::CONFLICT, &title, &main).await,
        Ok(None) => {
            let what = format!("there is no agent {}.", name.as_str());
            pages::missing(d, user, headers, path, &what).await
        }
        Err(e) => d.failed(user, headers, path, &e).await,
    }
}

/// A refused room post: the room page with the error box and kept text.
async fn room_conflict(
    d: &Dash,
    user: &User,
    headers: &HeaderMap,
    room: &RoomId,
    path: &str,
    e: &ErrorBody,
    kept: &Kept,
) -> Response {
    let title = format!("#{room}");
    match pages::room_main(d, user, room, Some((e, kept))).await {
        Ok(Some(main)) => d.page(user, headers, path, StatusCode::CONFLICT, &title, &main).await,
        Ok(None) => {
            let what = format!("there is no room {}.", room.as_str());
            pages::missing(d, user, headers, path, &what).await
        }
        Err(e) => d.failed(user, headers, path, &e).await,
    }
}

/// A refused thread post: the thread page with the error box and kept text.
async fn thread_conflict(
    d: &Dash,
    user: &User,
    headers: &HeaderMap,
    thread: (&RoomId, i64),
    path: &str,
    e: &ErrorBody,
    kept: &Kept,
) -> Response {
    let (room, top_id) = thread;
    let title = format!("#{room} thread {top_id}");
    match pages::thread_main(d, user, room, top_id, Some((e, kept))).await {
        Ok(Some(main)) => d.page(user, headers, path, StatusCode::CONFLICT, &title, &main).await,
        Ok(None) => {
            let what = format!("there is no thread {top_id} in #{}.", room.as_str());
            pages::missing(d, user, headers, path, &what).await
        }
        Err(e) => d.failed(user, headers, path, &e).await,
    }
}

/// A refused action with no conversation page to show: the error box and
/// a link back to `back`.
async fn chat_conflict(
    d: &Dash,
    user: &User,
    headers: &HeaderMap,
    back: &str,
    title: &str,
    e: &ErrorBody,
) -> Response {
    let main = refused(title, &error_box(e), back);
    d.page(user, headers, back, StatusCode::CONFLICT, title, &main).await
}
