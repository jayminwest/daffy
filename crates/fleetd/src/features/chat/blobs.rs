//! The attachments (`fleetd/chat.md`, "Attachments"): `/chat/blobs/<hash>`,
//! same-origin and served only by its hash, and the operator's upload to a
//! DM or a room.
//!
//! `blob_display` decides the answer: `image/png`, `image/jpeg`, `image/gif`
//! and `image/webp` are `inline`, every other type (SVG included) is
//! `attachment` with `application/octet-stream`. Every answer carries
//! `X-Content-Type-Options: nosniff`, so a browser never guesses a type.
//! The bytes never leave the fleet (P6): there is no upload host.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::AgentName;
use daffy_core::fleet::auth::User;
use daffy_core::fleet::chat::{
    self, AttachmentMeta, BlobDisplay, BlobHash, ChatCaller, Conversation, RoomId, blob_display,
};
use serde_json::json;

use super::wire;
use super::{Chat, refuse};
use crate::features::auth::Operator;

/// `GET /chat/blobs/<hash>`: one attachment, inline or as a download.
pub(super) async fn serve(State(chat): State<Chat>, Path(hash): Path<String>) -> Response {
    answer(&chat, &hash).await
}

/// `POST /chat/dm/<agent>/blob`: the operator's upload to a DM, as raw bytes
/// or as a `multipart/form-data` form's first file.
pub(super) async fn upload_dm(
    State(chat): State<Chat>,
    Operator(user): Operator,
    Path(agent): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Ok(name) = AgentName::parse(&agent) else { return refuse::body(&refuse::no_agent(&agent)) };
    upload(&chat, &user, &Conversation::Dm(name), headers, body).await
}

/// `POST /chat/rooms/<room>/blob`: the operator's upload to a room.
pub(super) async fn upload_room(
    State(chat): State<Chat>,
    Operator(user): Operator,
    Path(room): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let conv = match RoomId::parse(&room) {
        Ok(room) => Conversation::Room(room),
        Err(e) => return refuse::body(&refuse::room_refused(&e)),
    };
    upload(&chat, &user, &conv, headers, body).await
}

/// The blob `hash`, with the headers [`blob_display`] gives, or 404.
pub(super) async fn answer(chat: &Chat, raw: &str) -> Response {
    let Some(hash) = BlobHash::parse(raw) else { return missing(raw) };
    match chat.read(move |db| chat::fetch_blob(db, &hash)).await {
        Ok(Some((meta, data))) => blob(&meta, &data),
        Ok(None) => missing(raw),
        Err(e) => refuse::body(&e),
    }
}

/// 404 for a blob that is not stored: `no such attachment: <hash>.`
fn missing(hash: &str) -> Response {
    let body = ErrorBody::new("not_found", format!("no such attachment: {hash}."), None);
    refuse::body(&body)
}

/// One blob's answer: its type, its disposition and `nosniff`.
fn blob(meta: &AttachmentMeta, data: &[u8]) -> Response {
    let (kind, disposition) = match blob_display(&meta.mime) {
        BlobDisplay::InlineImage => (meta.mime.clone(), "inline".to_owned()),
        BlobDisplay::Download => (
            "application/octet-stream".to_owned(),
            format!("attachment; filename=\"{}\"", wire::filename_safe(&meta.name)),
        ),
    };
    let mut res = (StatusCode::OK, data.to_vec()).into_response();
    let headers = res.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&kind) {
        headers.insert(CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(CONTENT_DISPOSITION, value);
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    res
}

/// The operator's upload: the file of the request, stored content-addressed
/// in the transaction that names its hash.
async fn upload(
    chat: &Chat,
    user: &User,
    conv: &Conversation,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(e) = known(chat, conv).await {
        return refuse::body(&e);
    }
    let (name, mime, data) = match wire::part(&headers, &body) {
        Ok(part) => part,
        Err(e) => return refuse::body(&e),
    };
    let caller = ChatCaller::Operator { id: user.id.clone(), read_only: user.read_only };
    let now = chat.now();
    let stored = chat
        .write(move |db| Ok(chat::store_blob(db, &caller, &name, &mime, &data, now)))
        .await;
    match stored {
        Ok(Ok(meta)) => Json(json!({
            "hash": meta.hash.as_str(),
            "name": meta.name,
            "mime": meta.mime,
            "bytes": meta.bytes,
        }))
        .into_response(),
        Ok(Err(e)) => refuse::body(&refuse::attach_error(&e)),
        Err(e) => refuse::body(&e),
    }
}

/// The refusal of an upload to `conv`: an agent the fleet has, or a room.
async fn known(chat: &Chat, conv: &Conversation) -> Result<(), ErrorBody> {
    match conv {
        Conversation::Dm(name) => {
            let agent = name.clone();
            let found = chat
                .read(move |db| daffy_core::fleet::definitions::is_agent(db.db(), &agent))
                .await?;
            if found { Ok(()) } else { Err(refuse::no_agent(name.as_str())) }
        }
        Conversation::Room(room) => {
            let rooms = chat.rooms().await?;
            if rooms.contains(room) {
                Ok(())
            } else {
                Err(refuse::no_room(room.as_str(), &rooms))
            }
        }
    }
}
