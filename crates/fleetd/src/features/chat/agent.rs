//! An agent's own routes (`fleetd/chat.md`, "Callers and routes";
//! `agentd/channels/web.md`, "Outbound"): its `send` with the step's
//! idempotency key, the `verify` a recovery asks, and an attachment up and
//! down.
//!
//! The caller is the VM the edge names (`X-Exedev-Source-Vm`,
//! `fleetd/auth.md`, "Caller"), so a message's sender is the agent that sent
//! it, never a text's claim (O15). A name that is no agent of the fleet is
//! 404 before any write.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::AgentName;
use daffy_core::fleet::chat::{self, ChatCaller, IdemKey, MessageBody};
use serde_json::{Value, json};

use super::wire::{self, KeyBody, SendBody};
use super::{Chat, blobs, refuse};
use crate::features::definitions;
use crate::http::Caller;

/// `POST /v1/chat/send {place, text, blobs, key}`: one message and its
/// deliveries, one transaction, idempotent on `key` (O22). `{id, conv}`.
pub(super) async fn send(
    State(chat): State<Chat>,
    Caller(agent): Caller,
    Json(body): Json<SendBody>,
) -> Response {
    if let Some(refused) = definitions::unknown(chat.fleet(), &agent).await {
        return refused;
    }
    match post(&chat, &agent, &body).await {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => refuse::body(&e),
    }
}

/// The post of an agent's send.
async fn post(chat: &Chat, agent: &AgentName, body: &SendBody) -> Result<Value, ErrorBody> {
    let place = body.place.place().ok_or_else(|| refuse::invalid_place(&body.place.conv))?;
    let key = IdemKey::parse(&body.key).map_err(refuse::send_refused)?;
    let message = MessageBody { text: body.text.clone(), blobs: wire::hashes(&body.blobs)? };
    chat.target(&place, Some(agent)).await?;
    let caller = ChatCaller::Agent(agent.clone());
    let id = chat.post(&place, &caller, &message, &key).await?;
    Ok(json!({"id": id, "conv": place.conversation.key()}))
}

/// `POST /v1/chat/verify {key}`: whether the key committed, so a recovered
/// step knows if it must post again (O22).
pub(super) async fn verify(
    State(chat): State<Chat>,
    Caller(agent): Caller,
    Json(body): Json<KeyBody>,
) -> Response {
    if let Some(refused) = definitions::unknown(chat.fleet(), &agent).await {
        return refused;
    }
    let Ok(key) = IdemKey::parse(&body.key) else {
        return Json(json!({"happened": false})).into_response();
    };
    match chat.read(move |db| chat::posted_message(db, &key)).await {
        Ok(Some(id)) => Json(json!({"happened": true, "id": id})).into_response(),
        Ok(None) => Json(json!({"happened": false})).into_response(),
        Err(e) => refuse::body(&e),
    }
}

/// `POST /v1/chat/blob` with the raw bytes, `Content-Type` and
/// `X-Daffy-Filename`: `{hash, name, mime, bytes}`. Content-addressed, so a
/// retried upload stores nothing new.
pub(super) async fn upload(
    State(chat): State<Chat>,
    Caller(agent): Caller,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(refused) = definitions::unknown(chat.fleet(), &agent).await {
        return refused;
    }
    let name = wire::filename(&headers).unwrap_or_else(|| "attachment".to_owned());
    let mime = wire::mime(&headers);
    let caller = ChatCaller::Agent(agent);
    let now = chat.now();
    let data = body.to_vec();
    let stored =
        chat.write(move |db| Ok(chat::store_blob(db, &caller, &name, &mime, &data, now))).await;
    match stored {
        Ok(Ok(meta)) => Json(wire::blob(&meta)).into_response(),
        Ok(Err(e)) => refuse::body(&refuse::attach_error(&e)),
        Err(e) => refuse::body(&e),
    }
}

/// `GET /v1/chat/blob/<hash>`: the bytes the item's `meta` names, with the
/// headers `/chat/blobs/<hash>` gives.
pub(super) async fn download(State(chat): State<Chat>, Path(hash): Path<String>) -> Response {
    blobs::answer(&chat, &hash).await
}
