//! Chat's wire shapes: what a route or an op takes, and the JSON it answers
//! (`fleetd/chat.md`, "Callers and routes").
//!
//! A conversation's key is `dm/<agent>` or `room/<slug>`; a request may also
//! write `dm:<agent>` and `room:<slug>`. A place is a conversation and, in a
//! room, the thread's root.

use axum::http::HeaderMap;
use base64::Engine as _;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::AgentName;
use daffy_core::fleet::chat::{
    AttachmentMeta, BlobHash, Conversation, IdemKey, Message, MessageId, Place, RoomId, StoredBody,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::refuse;

/// The header an upload names its file with.
const FILENAME: &str = "x-daffy-filename";

/// The header an upload's type is in.
const TYPE: &str = "content-type";

/// The type of a file with no type and no usable extension.
pub(super) const OCTET: &str = "application/octet-stream";

/// A place as a request names it: `dm/<agent>` or `room/<slug>`, and the
/// thread's root for a reply.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct PlaceBody {
    /// The conversation's key.
    pub conv: String,
    /// The thread's root, if the message is a reply.
    #[serde(default)]
    pub thread: Option<i64>,
}

impl PlaceBody {
    /// The place, or `None` when `conv` names no conversation.
    pub(super) fn place(&self) -> Option<Place> {
        let place = place(&self.conv)?;
        Some(match self.thread {
            Some(root) => Place::in_thread(place.conversation, MessageId(root)),
            None => place,
        })
    }
}

/// `POST /v1/chat/send`: an agent's message, its attachments and its step's
/// key (O22).
#[derive(Debug, Clone, Deserialize)]
pub(super) struct SendBody {
    pub place: PlaceBody,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub blobs: Vec<String>,
    pub key: String,
}

/// `POST /v1/chat/verify`: the key of a step that may have posted.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct KeyBody {
    pub key: String,
}

/// `POST /chat/send`: an operator's message, from a script or a page.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct OperatorBody {
    /// `dm/<agent>`, `room/<slug>`, or a bare agent or room name.
    pub to: String,
    #[serde(default)]
    pub text: String,
    /// The form's one id; a send of the same id is one message (O22).
    #[serde(default)]
    pub msg_id: Option<String>,
    #[serde(default)]
    pub blobs: Vec<String>,
}

/// `POST /chat/api/rooms`: a new room and its member agents.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct RoomBody {
    pub slug: String,
    #[serde(default)]
    pub members: Vec<String>,
}

/// `POST /chat/api/rooms/<room>/members`: a room's member agents.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct MembersBody {
    #[serde(default)]
    pub members: Vec<String>,
}

/// `POST /chat/api/read`: the operator's cursor for a conversation.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct ReadBody {
    pub conv: String,
    pub through: i64,
}

/// `POST /chat/api/redact`: the message an operator clears.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct RedactBody {
    pub msg: i64,
}

/// `GET /chat/api/messages`: one page of a conversation.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct PageQuery {
    pub conv: String,
    #[serde(default)]
    pub thread: Option<i64>,
    #[serde(default)]
    pub before: Option<i64>,
    #[serde(default)]
    pub limit: Option<u32>,
}

/// One attachment of a control socket send: its bytes in base64, as the
/// fleet VM's `daffy fleet send` read them.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct FileBody {
    pub name: String,
    #[serde(default)]
    pub mime: Option<String>,
    pub data: String,
}

/// `chat_send`: the control socket's form of `POST /chat/send`.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct ControlSend {
    pub to: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub files: Vec<FileBody>,
    #[serde(default)]
    pub msg_id: Option<String>,
}

/// The conversation `key` names: `dm/<agent>`, `dm:<agent>`, `room/<slug>`
/// or `room:<slug>`.
pub(super) fn conversation(key: &str) -> Option<Conversation> {
    let key = key.trim();
    if let Some(agent) = key.strip_prefix("dm:").or_else(|| key.strip_prefix("dm/")) {
        return AgentName::parse(agent).ok().map(Conversation::Dm);
    }
    let room = key.strip_prefix("room:").or_else(|| key.strip_prefix("room/"))?;
    RoomId::parse(room).ok().map(Conversation::Room)
}

/// The place `key` names: a conversation and, in a room, the thread's root
/// (`room:daffy/398`).
pub(super) fn place(key: &str) -> Option<Place> {
    let key = key.trim();
    if let Some(rest) = key.strip_prefix("room:").or_else(|| key.strip_prefix("room/"))
        && let Some((room, root)) = rest.split_once('/')
        && let Ok(room) = RoomId::parse(room)
        && let Ok(root) = root.parse::<i64>()
    {
        return Some(Place::in_thread(Conversation::Room(room), MessageId(root)));
    }
    conversation(key).map(Place::top)
}

/// The key of a send: a person's own `msg_id`, else 16 random bytes in hex
/// (`fleetd/chat.md`, "IdemKey").
///
/// # Errors
///
/// `too_long` for an `msg_id` that makes the key over
/// [`MAX_KEY_BYTES`](daffy_core::fleet::chat::MAX_KEY_BYTES) bytes.
pub(super) fn key(msg_id: Option<&str>) -> Result<IdemKey, ErrorBody> {
    let id = msg_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map_or_else(|| uuid::Uuid::new_v4().simple().to_string(), str::to_owned);
    IdemKey::parse(&format!("operator/{id}")).map_err(|e| refuse::send_refused(&e))
}

/// The hashes a send names.
///
/// # Errors
///
/// `attachment_refused` for a value that is no blob's hash.
pub(super) fn hashes(list: &[String]) -> Result<Vec<BlobHash>, ErrorBody> {
    list.iter().map(|hash| BlobHash::parse(hash).ok_or_else(|| refuse::attachment(hash))).collect()
}

/// `{hash, name, mime, bytes}`: one attachment's metadata.
pub(super) fn blob(meta: &AttachmentMeta) -> Value {
    json!({
        "hash": meta.hash.as_str(),
        "name": meta.name,
        "mime": meta.mime,
        "bytes": meta.bytes,
    })
}

/// One message as the API answers it: its text and attachments, or its
/// redaction, with the sender fleetd verified (O15).
pub(super) fn message(message: &Message, blobs: &[AttachmentMeta]) -> Value {
    let (kind, id) = message.sender.parts();
    let mut value = json!({
        "id": message.id,
        "conv": message.conversation.key(),
        "thread": message.thread,
        "sender": {"kind": kind, "id": id},
        "at": message.created_at.as_millis(),
    });
    match &message.body {
        StoredBody::Live(body) => {
            value["text"] = json!(body.text);
            value["blobs"] = Value::Array(blobs.iter().map(blob).collect());
            value["redacted"] = Value::Null;
        }
        StoredBody::Redacted { by, at } => {
            value["text"] = Value::Null;
            value["blobs"] = json!([]);
            value["redacted"] = json!({"by": by, "at": at.as_millis()});
        }
    }
    value
}

/// The file name an upload's header names.
pub(super) fn filename(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(FILENAME)?.to_str().ok()?.trim();
    (!raw.is_empty()).then(|| raw.to_owned())
}

/// The type an upload's header names, without its parameters, else
/// [`OCTET`].
pub(super) fn mime(headers: &HeaderMap) -> String {
    let raw = headers.get(TYPE).and_then(|v| v.to_str().ok());
    let kind = raw.and_then(|v| v.split(';').next()).map(str::trim).unwrap_or_default();
    if kind.is_empty() { OCTET.to_owned() } else { kind.to_owned() }
}

/// `name` with the characters a `Content-Disposition` cannot hold replaced:
/// `"`, `\`, CR and LF.
pub(super) fn filename_safe(name: &str) -> String {
    name.chars().map(|c| if matches!(c, '"' | '\\' | '\r' | '\n') { '_' } else { c }).collect()
}

/// The type of a file named `name`: from its extension, else [`OCTET`].
pub(super) fn guess(name: &str) -> String {
    let ext = name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase());
    let kind = match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("pdf") => "application/pdf",
        Some("txt") => "text/plain",
        Some("md") => "text/markdown",
        Some("json") => "application/json",
        Some("csv") => "text/csv",
        Some("zip") => "application/zip",
        Some("svg") => "image/svg+xml",
        _ => OCTET,
    };
    kind.to_owned()
}

/// The bytes of a base64 field.
///
/// # Errors
///
/// `attachment_refused` for a value that is not base64.
pub(super) fn decode(data: &str) -> Result<Vec<u8>, ErrorBody> {
    base64::engine::general_purpose::STANDARD
        .decode(data.trim())
        .map_err(|_| ErrorBody::new("attachment_refused", "an attachment is not base64.", None))
}

/// The file of an operator's upload: the first file of a
/// `multipart/form-data` body, else the raw bytes with `Content-Type` and
/// `X-Daffy-Filename`.
///
/// # Errors
///
/// `attachment_refused` for a multipart body that names no file.
pub(super) fn part(
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(String, String, Vec<u8>), ErrorBody> {
    if let Some(boundary) = boundary(headers) {
        return multipart(&boundary, body);
    }
    let name = filename(headers).unwrap_or_else(|| "attachment".to_owned());
    Ok((name, mime(headers), body.to_vec()))
}

/// The boundary of a `multipart/form-data` body.
fn boundary(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(TYPE)?.to_str().ok()?;
    let mut parts = raw.split(';').map(str::trim);
    if !parts.next()?.eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    let found = parts.find_map(|p| p.strip_prefix("boundary="))?;
    let found = found.trim_matches('"');
    (!found.is_empty()).then(|| found.to_owned())
}

/// The first file of a `multipart/form-data` body: `--<boundary>CRLF`,
/// the part's headers, a blank line, its bytes, and the next boundary.
fn multipart(boundary: &str, body: &[u8]) -> Result<(String, String, Vec<u8>), ErrorBody> {
    let marker = format!("--{boundary}").into_bytes();
    let mut from = 0;
    while let Some(found) = find(body, &marker, from) {
        let start = found + marker.len();
        if body[start..].starts_with(b"--") {
            break;
        }
        let Some(head) = find(body, b"\r\n\r\n", start) else { break };
        let data = head + 4;
        let Some(end) = find(body, &marker, data) else { break };
        let headers = String::from_utf8_lossy(&body[start..head]);
        if let Some(name) = parameter(&headers, "filename") {
            let kind = header(&headers, TYPE).unwrap_or_else(|| OCTET.to_owned());
            let stop = end.saturating_sub(2).max(data);
            return Ok((name, kind, body[data..stop].to_vec()));
        }
        from = end;
    }
    Err(ErrorBody::new("attachment_refused", "the upload names no file.", None))
}

/// The first place `needle` is in `haystack` at or after `from`.
fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    let last = haystack.len().checked_sub(needle.len())?;
    (from..=last).find(|&at| haystack[at..].starts_with(needle))
}

/// The value of header `name` in a part's headers.
fn header(headers: &str, name: &str) -> Option<String> {
    headers.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim().to_owned())
    })
}

/// The value of parameter `name` of a part's `Content-Disposition`.
fn parameter(headers: &str, name: &str) -> Option<String> {
    let line = header(headers, "content-disposition")?;
    let found = line.split(';').map(str::trim).find_map(|part| {
        let (key, value) = part.split_once('=')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim().trim_matches('"').to_owned())
    })?;
    (!found.is_empty()).then_some(found)
}
