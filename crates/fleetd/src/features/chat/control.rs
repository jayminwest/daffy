//! The control socket's chat ops (`fleetd/chat.md`, "Callers and routes"):
//! `chat_send` and `chat_redact`, for `daffy fleet send` on the fleet VM.
//!
//! The socket serves only the operator's uid (`fleetd/supervision.md`,
//! "Commands (CLI on the fleet VM)"), so both post and redact as the
//! operator: no HTTP client, no login, no credential on the fleet VM.

use daffy_core::control::ErrorBody;
use daffy_core::fleet::chat::{self, BlobHash, ChatCaller, MessageBody, MessageId};
use serde_json::{Value, json};

use super::wire::{self, ControlSend, FileBody};
use super::{Chat, api, refuse};

/// `chat_send {to, text, files, msg_id}`: one message from the operator, its
/// attachments stored first, and the deliveries of its conversation.
pub(super) async fn send(chat: Chat, request: Value) -> Result<Value, ErrorBody> {
    let body: ControlSend = serde_json::from_value(request).map_err(|e| {
        ErrorBody::new(
            "invalid",
            format!("chat_send takes {{to, text, files, msg_id}}: {e}"),
            None,
        )
    })?;
    let place = chat.place(&body.to).await?;
    let key = wire::key(body.msg_id.as_deref())?;
    let blobs = store(&chat, &body.files).await?;
    let count = body.files.len();
    let message = MessageBody { text: body.text, blobs };
    let caller = ChatCaller::ControlSocket;
    let id = chat.post(&place, &caller, &message, &key).await?;
    Ok(json!({"id": id, "conv": place.conversation.key(), "files": count}))
}

/// `chat_redact {msg}`: clears a message's text and its blobs, and says
/// which agents still hold it (O16).
pub(super) async fn redact(chat: Chat, request: Value) -> Result<Value, ErrorBody> {
    let msg = request
        .get("msg")
        .and_then(Value::as_i64)
        .ok_or_else(|| ErrorBody::new("invalid", "chat_redact takes {msg}", None))?;
    api::redact_message(&chat, MessageId(msg), &ChatCaller::ControlSocket).await
}

/// Stores each attachment of a send and gives its hash. Content-addressed,
/// so a retried send of the same file stores nothing new.
async fn store(chat: &Chat, files: &[FileBody]) -> Result<Vec<BlobHash>, ErrorBody> {
    let mut hashes = Vec::with_capacity(files.len());
    for file in files {
        let data = wire::decode(&file.data)?;
        let mime = file.mime.clone().unwrap_or_else(|| wire::guess(&file.name));
        let (name, caller) = (file.name.clone(), ChatCaller::ControlSocket);
        let now = chat.now();
        let stored = chat
            .write(move |db| Ok(chat::store_blob(db, &caller, &name, &mime, &data, now)))
            .await?;
        match stored {
            Ok(meta) => hashes.push(meta.hash),
            Err(e) => return Err(refuse::attach_error(&e)),
        }
    }
    Ok(hashes)
}
