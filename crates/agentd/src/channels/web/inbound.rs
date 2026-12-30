//! The `web` channel's inbound side (`agentd/channels/web.md`,
//! "Inbound"): the item of a `chat` row of fleetd's queue, and the download
//! of each attachment to `<data>/chat-in/<msg>/` before `inbox::receive`.
//!
//! The poll, the ack and the backoff are the shared dispatcher's
//! (`crate::channels::inbound`).

use std::collections::BTreeMap;
use std::future::Future;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use daffy_core::Timestamp;
use daffy_core::channels::Address;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::AgentName;
use daffy_core::fleet::chat::{FAMILY, RoomId};
use daffy_core::fleet::inbound::{Item, answered};
use daffy_core::log::Source;
use daffy_core::log::payloads::InboxItem;
use serde_json::{Value, json};

use super::{Api, ApiError, Inner};
use crate::channels::inbound::{Handler, NO_INTEGRATION};

/// The most bytes of one attachment the VM stores: 20 MB
/// (`fleetd/chat.md`, "Attachments").
const MAX_BLOB_BYTES: u64 = 20 * 1024 * 1024;
/// Retries of a failed fetch: 3, each waiting 1 s doubled.
const RETRIES: u32 = 3;
const FIRST_BACKOFF: Duration = Duration::from_secs(1);

impl Handler for Inner {
    fn families(&self) -> &'static [&'static str] {
        &[FAMILY, "chat"]
    }

    fn item<'a>(
        &'a self,
        it: &'a Item,
        agents: &'a BTreeMap<String, String>,
    ) -> Pin<Box<dyn Future<Output = Result<Option<InboxItem>, String>> + Send + 'a>> {
        Box::pin(async move {
            let Ok(mut item) = item(it, agents) else {
                // A row that makes no item is acked too: it never will.
                return Ok(None);
            };
            self.fetch_blobs(&mut item).await;
            Ok(Some(item))
        })
    }
}

impl Inner {
    /// Downloads each attachment of `item` to `<data>/chat-in/<msg>/` before
    /// `receive`, and writes its path or the failure into `body` and
    /// `meta.blobs` ("Inbound").
    async fn fetch_blobs(&self, item: &mut InboxItem) {
        let Some(blobs) = item.meta["blobs"].as_array().cloned() else { return };
        if blobs.is_empty() {
            return;
        }
        let msg = item.meta["msg"].as_i64().unwrap_or_default();
        let dir = self.data.join("chat-in").join(msg.to_string());
        let mut lines = Vec::new();
        let mut metas = Vec::new();
        for (n, blob) in blobs.iter().enumerate() {
            let hash = blob["hash"].as_str().unwrap_or_default();
            let name = blob["name"].as_str().unwrap_or("attachment");
            let mime = blob["mime"].as_str().unwrap_or("application/octet-stream");
            let bytes = blob["bytes"].as_u64().unwrap_or_default();
            let mut meta = blob.clone();
            match fetch(&self.api, hash, &dir, n, name).await {
                Ok(path) => {
                    let shown = path.display().to_string();
                    meta["path"] = json!(shown);
                    meta["fetched"] = json!(true);
                    lines.push(format!("{name} ({mime}, {bytes}) at {shown}"));
                }
                Err(FetchError::Fetch(e)) => {
                    meta["fetched"] = json!(false);
                    lines.push(format!("attachment {name} could not be fetched: {e}"));
                }
                Err(FetchError::Save(e)) => {
                    meta["fetched"] = json!(false);
                    lines.push(format!("could not save {name}: {e}"));
                }
            }
            metas.push(meta);
        }
        item.meta["blobs"] = Value::Array(metas);
        for line in lines {
            append_line(&mut item.body, &line);
        }
    }
}

/// Appends `line` to `body`, on a new line when `body` is not empty.
fn append_line(body: &mut String, line: &str) {
    if body.is_empty() {
        body.push_str(line);
    } else {
        body.push('\n');
        body.push_str(line);
    }
}

/// One attachment of a chat item: `{hash, name, mime, bytes}`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Blob {
    hash: String,
    name: String,
    mime: String,
    bytes: u64,
}

impl Blob {
    fn of(v: &Value) -> Option<Self> {
        Some(Self {
            hash: v["hash"].as_str()?.to_owned(),
            name: v["name"].as_str().filter(|n| !n.is_empty()).unwrap_or("attachment").to_owned(),
            mime: v["mime"]
                .as_str()
                .filter(|m| !m.is_empty())
                .unwrap_or("application/octet-stream")
                .to_owned(),
            bytes: v["bytes"].as_u64().unwrap_or_default(),
        })
    }

    fn meta(&self) -> Value {
        json!({"name": self.name, "mime": self.mime, "bytes": self.bytes, "hash": self.hash})
    }
}

/// The fields of a chat row's event, from either wire shape: fleetd's
/// `{kind, message_id, conversation, thread_id, sender: "kind:id", text,
/// attachments, created_at, addressed}` (`crates/core/src/fleet/chat`)
/// or the spec's `{msg, conv, room, thread, sender: {kind, id, name}, text,
/// blobs, at, addressed}` (`fleetd/chat.md`, "Inbound queue").
struct Chat {
    msg: i64,
    /// `dm:<agent>` or `room:<slug>`.
    conv: String,
    room: Option<String>,
    thread: Option<i64>,
    sender_kind: String,
    sender_id: String,
    sender_name: Option<String>,
    text: String,
    blobs: Vec<Blob>,
    at: i64,
    addressed: String,
}

impl Chat {
    fn parse(event: &Value) -> Result<Self, String> {
        let msg = event["message_id"]
            .as_i64()
            .or_else(|| event["msg"].as_i64())
            .ok_or_else(|| "a chat item has no message id".to_owned())?;
        let (conv, room) = conversation(event)?;
        let thread = event["thread_id"].as_i64().or_else(|| event["thread"].as_i64());
        let (sender_kind, sender_id, sender_name) = sender(&event["sender"])?;
        let text = event["text"].as_str().unwrap_or_default().to_owned();
        let list = event["attachments"].as_array().or_else(|| event["blobs"].as_array());
        let blobs: Vec<Blob> = list.into_iter().flatten().filter_map(Blob::of).collect();
        let at = event["created_at"].as_i64().or_else(|| event["at"].as_i64()).unwrap_or_default();
        let addressed = event["addressed"].as_str().unwrap_or_default().to_owned();
        if !matches!(addressed.as_str(), "dm" | "mention" | "broadcast" | "thread" | "ambient") {
            return Err(format!("a chat item has an unknown addressed: {addressed:?}"));
        }
        Ok(Self {
            msg,
            conv,
            room,
            thread,
            sender_kind,
            sender_id,
            sender_name,
            text,
            blobs,
            at,
            addressed,
        })
    }
}

/// The conversation of a chat event as `dm:<agent>` or `room:<slug>`, with
/// the room when it is one.
fn conversation(event: &Value) -> Result<(String, Option<String>), String> {
    let field = event["conversation"].as_str().or_else(|| event["conv"].as_str());
    let raw = field.unwrap_or_default();
    if let Some(agent) = raw.strip_prefix("dm/").or_else(|| raw.strip_prefix("dm:")) {
        if AgentName::parse(agent).is_err() {
            return Err(format!("a chat item names no agent: {raw:?}"));
        }
        return Ok((format!("dm:{agent}"), None));
    }
    let room = raw
        .strip_prefix("room/")
        .or_else(|| raw.strip_prefix("room:"))
        .or_else(|| event["room"].as_str())
        .ok_or_else(|| format!("a chat item names no conversation: {raw:?}"))?;
    if !RoomId::is_valid(room) {
        return Err(format!("a chat item names no room: {raw:?}"));
    }
    Ok((format!("room:{room}"), Some(room.to_owned())))
}

/// The kind, id and name of a chat event's `sender`: `"kind:id"` (fleetd)
/// or `{kind, id, name}` (the spec).
fn sender(v: &Value) -> Result<(String, String, Option<String>), String> {
    let (kind, id, name) = if let Some(s) = v.as_str() {
        let (kind, id) =
            s.split_once(':').ok_or_else(|| format!("a chat sender names no kind: {s:?}"))?;
        (kind.to_owned(), id.to_owned(), None)
    } else if let Some(o) = v.as_object() {
        let field = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        (field("kind"), field("id"), o.get("name").and_then(Value::as_str).map(str::to_owned))
    } else {
        return Err("a chat item has no sender".to_owned());
    };
    if !matches!(kind.as_str(), "operator" | "agent" | "external") || id.is_empty() {
        return Err(format!("a chat item has an unknown sender: {kind}:{id}"));
    }
    Ok((kind, id, name))
}

/// The reply address of a chat item, from its `meta` ("Addresses"):
/// `chat:dm/<agent>` for `dm:<agent>`, `chat:<room>` for `room:<room>`,
/// with `/<thread>` when it is in one. `None` when `meta` names no valid
/// conversation.
#[must_use]
pub(super) fn source(meta: &Value) -> Option<Address> {
    let conv = meta["conv"].as_str()?;
    let base = match conv.split_once(':') {
        Some(("dm", agent)) => format!("chat:dm/{agent}"),
        Some(("room", room)) => format!("chat:{room}"),
        _ => return None,
    };
    let path = match meta["thread"].as_i64() {
        Some(thread) => format!("{base}/{thread}"),
        None => base,
    };
    Address::parse(&path).ok()
}

/// The inbox item of a `chat` row (`agentd/channels/web.md`, "Inbound").
/// `agents` is the poll's map; the item's sender is fleetd's verified
/// `sender`, and `allow_from`'s `agents` matches `meta.sender_kind`.
///
/// # Errors
///
/// The text of a row that is not a chat item this adapter can build; the
/// row is then acked unread.
pub(super) fn item(row: &Item, _agents: &BTreeMap<String, String>) -> Result<InboxItem, String> {
    let chat = Chat::parse(&row.event)?;
    let sender = match chat.sender_kind.as_str() {
        "operator" => "operator".to_owned(),
        "agent" => chat.sender_id.clone(),
        _ => {
            let name = chat.sender_name.clone().unwrap_or_else(|| chat.sender_id.clone());
            format!("{} ({name})", chat.sender_id)
        }
    };
    let mut meta = json!({
        "msg": chat.msg,
        "conv": chat.conv,
        "sender_kind": chat.sender_kind,
        "sender": chat.sender_id,
        "addressed": chat.addressed,
    });
    if let Some(room) = &chat.room {
        meta["room"] = json!(room);
    }
    if let Some(thread) = chat.thread {
        meta["thread"] = json!(thread);
    }
    if !chat.blobs.is_empty() {
        meta["blobs"] = Value::Array(chat.blobs.iter().map(Blob::meta).collect());
    }
    let source =
        source(&meta).ok_or_else(|| format!("a chat item has no address: {}", meta["conv"]))?;
    Ok(InboxItem {
        source: Source::new(source.to_string()),
        sender: Some(sender),
        sent_at: Timestamp(chat.at),
        dedupe_key: format!("chat:{}", chat.msg),
        body: chat.text,
        meta,
        ambient: chat.addressed == "ambient",
    })
}

/// Why one attachment is not on the VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FetchError {
    /// The call failed (after its retries): its text.
    Fetch(String),
    /// The file could not be written: its text.
    Save(String),
}

/// One attachment `hash` to `dir/<n>-<name>` (`<n>-attachment` when `name`
/// is not a plain file name), mode `0600` ("Inbound"). A failed fetch is
/// retried [`RETRIES`] times with a doubled backoff; a write failure is not
/// retried.
pub(super) async fn fetch(
    api: &Api,
    hash: &str,
    dir: &Path,
    n: usize,
    name: &str,
) -> Result<PathBuf, FetchError> {
    let path = dir.join(file_name(n, name));
    let mut backoff = FIRST_BACKOFF;
    let mut tries = 0;
    loop {
        match fetch_once(api, hash, dir, &path).await {
            Ok(()) => return Ok(path),
            Err(FetchError::Save(e)) => return Err(FetchError::Save(e)),
            Err(FetchError::Fetch(e)) if tries >= RETRIES => return Err(FetchError::Fetch(e)),
            Err(FetchError::Fetch(_)) => {
                tries += 1;
                tokio::time::sleep(backoff).await;
                backoff *= 2;
            }
        }
    }
}

/// One download of `hash` into `path`.
async fn fetch_once(api: &Api, hash: &str, dir: &Path, path: &Path) -> Result<(), FetchError> {
    let res = api.blob(hash).await.map_err(|e| FetchError::Fetch(describe(&e)))?;
    let status = res.status().as_u16();
    if !(200..300).contains(&status) {
        let body = res.text().await.unwrap_or_default();
        let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        let text = match ErrorBody::of(&v) {
            Some(e) => e.error,
            None if status == 404 => NO_INTEGRATION.to_owned(),
            None => answered("the attachment", status, &body),
        };
        return Err(FetchError::Fetch(text));
    }
    std::fs::create_dir_all(dir).map_err(|e| FetchError::Save(e.to_string()))?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| FetchError::Save(e.to_string()))?;
    match write_body(res, &mut file).await {
        Ok(()) => Ok(()),
        Err(e) => {
            drop(file);
            let _ = std::fs::remove_file(path);
            Err(e)
        }
    }
}

/// Writes the body of `res` to `file`, stopping one over
/// [`MAX_BLOB_BYTES`].
async fn write_body(
    mut res: reqwest::Response,
    file: &mut std::fs::File,
) -> Result<(), FetchError> {
    let mut total: u64 = 0;
    loop {
        let chunk = match res.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(e) => {
                let text = format!("cannot read the attachment: {}", e.without_url());
                return Err(FetchError::Fetch(text));
            }
        };
        total = total.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        if total > MAX_BLOB_BYTES {
            let text =
                format!("the attachment is over the limit of 20 MB ({MAX_BLOB_BYTES} bytes)");
            return Err(FetchError::Fetch(text));
        }
        file.write_all(&chunk).map_err(|e| FetchError::Save(e.to_string()))?;
    }
    file.flush().map_err(|e| FetchError::Save(e.to_string()))?;
    Ok(())
}

/// `e` as the text of a failed download.
fn describe(e: &ApiError) -> String {
    match e {
        ApiError::NoIntegration => NO_INTEGRATION.to_owned(),
        ApiError::Refused(r) => r.error.clone(),
        ApiError::Other(text) => text.clone(),
    }
}

/// The file name of attachment `n` called `name`: `n-name` when `name` is
/// a plain file name (no `/`, `\`, NUL or control character, not `.` or
/// `..`), else `n-attachment`.
fn file_name(n: usize, name: &str) -> String {
    let plain = !name.is_empty()
        && name != "."
        && name != ".."
        && !name.chars().any(|c| matches!(c, '/' | '\\') || c.is_control());
    if plain { format!("{n}-{name}") } else { format!("{n}-attachment") }
}

/// The JSON Schema of the `web` channel's item `meta`
/// (`agentd/channels/web.md`, "Meta").
#[must_use]
pub(super) fn meta_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "msg": {"type": "integer"},
            "conv": {"type": "string"},
            "room": {"type": "string"},
            "thread": {"type": "integer"},
            "sender_kind": {"type": "string", "enum": ["operator", "agent", "external"]},
            "sender": {"type": "string"},
            "addressed": {
                "type": "string",
                "enum": ["dm", "mention", "broadcast", "thread", "ambient"]
            },
            "blobs": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "mime": {"type": "string"},
                        "bytes": {"type": "integer"},
                        "hash": {"type": "string"},
                        "path": {"type": "string"},
                        "fetched": {"type": "boolean"}
                    },
                    "required": ["name", "mime", "bytes", "hash"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["msg", "conv", "sender_kind", "sender", "addressed"],
        "additionalProperties": false
    })
}
