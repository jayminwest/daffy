//! The dashboard channel (`fleetd/dashboard.md`, "The dashboard channel"):
//! the `dashboard` family of `core/channels.md`. The pure half of both
//! sides; the inbound queue between them is [`super::inbound`].
//!
//! - fleetd: [`send`] checks a message from the send box and queues it
//!   with family [`FAMILY`]; [`transcript`] reads the conversation back
//!   from the agent's replica; [`arrival`] says when a message reaches an
//!   agent in each status.
//! - agentd: [`item`] turns a queued [`Event`] into an inbox item, with the
//!   meta of [`meta_schema`]. A send to `dashboard` has no effect outside
//!   the agent's log.

mod transcript;

use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::auth::User;
use super::supervision::Status;
use super::{Result, inbound};
use crate::Timestamp;
use crate::log::payloads::InboxItem;
use crate::log::{LogError, Source};

pub use transcript::{By, Delivery, Message, Transcript, transcript};

/// The inbound queue's family of dashboard items, and the item source.
pub const FAMILY: &str = "dashboard";

/// The largest text the agent's `send` to `dashboard` takes: the page shows
/// it whole.
pub const MAX_TEXT: usize = 64 * 1024;

/// The hex digits of a `msg_id`: 16 random bytes, made when fleetd renders
/// the send box.
const MSG_ID_LEN: usize = 32;

/// The queued event: what the operator sent, and who.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// The send box's hidden id: a second post of one form has the same.
    pub msg_id: String,
    pub text: String,
    /// The exe.dev user id.
    pub user: String,
    /// The exe.dev email; `""` if the login sent none.
    #[serde(default)]
    pub email: String,
    pub sent_at: Timestamp,
}

/// A message from the send box.
#[derive(Debug, Clone, Copy)]
pub struct Post<'a> {
    pub agent: &'a str,
    pub user: &'a User,
    pub msg_id: &'a str,
    pub text: &'a str,
}

/// Why fleetd queued no row for a send.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendRefusal {
    /// The running definition does not have `dashboard` in `channels.enabled`.
    #[error("{agent} does not enable the dashboard channel")]
    NotEnabled { agent: String },
    #[error("the message is empty")]
    Empty,
    #[error("the message has {len} bytes, more than the limit of {max}")]
    TooLong { len: usize, max: u64 },
    /// The form's `msg_id` is not 32 hex digits: not a form fleetd rendered.
    #[error("the form has no valid msg_id")]
    BadMsgId,
}

impl SendRefusal {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotEnabled { .. } => "dashboard_not_enabled",
            Self::Empty => "empty_message",
            Self::TooLong { .. } => "message_too_long",
            Self::BadMsgId => "bad_msg_id",
        }
    }

    /// What the operator does about it.
    #[must_use]
    pub fn hint(&self) -> &'static str {
        match self {
            Self::NotEnabled { .. } => "Add \"dashboard\" to channels.enabled in its definition.",
            Self::Empty => "Type a message, then send it.",
            Self::TooLong { .. } => {
                "Send a shorter message, or raise daffy.fleet.dashboardMaxText."
            }
            Self::BadMsgId => "Reload the page, then send again.",
        }
    }
}

/// When a message sent now reaches an agent in `status`: the send box's
/// note, after `<a> is <STATUS>: `. An item waits in fleetd's queue until
/// agentd polls it, then in the agent's inbox until a step boundary
/// (`core/inbox.md`, "Functions": `deliver`).
#[must_use]
pub fn arrival(status: &Status) -> &'static str {
    match status {
        Status::Idle => "the item wakes it now.",
        Status::Working | Status::Waiting(_) => "the item is delivered at the next step boundary.",
        Status::Paused => "the item waits in its inbox until it is resumed.",
        Status::Held => "the item waits in its inbox until it is released.",
        Status::Stopped => "the item waits in fleetd's queue until it is started.",
        Status::Vm(_) => "the item waits in fleetd's queue until the VM runs.",
        Status::Failed | Status::CrashLoop | Status::Silent => {
            "the item waits in fleetd's queue until agentd polls again."
        }
        Status::Rejected => {
            "the item arrives when agentd polls; this page shows it once replication resumes."
        }
    }
}

/// Whether `id` is a `msg_id` as fleetd renders it: 16 bytes, lowercase hex.
#[must_use]
pub fn valid_msg_id(id: &str) -> bool {
    id.len() == MSG_ID_LEN && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether the running definition of the agent whose replica is at
/// `replica` (the text of its last `definition_loaded`) has `dashboard` in
/// `channels.enabled`. No replica, or no definition loaded yet: no.
///
/// # Errors
///
/// SQLite failures on a replica file that exists.
pub fn enabled(replica: &Path) -> Result<bool, LogError> {
    if !replica.exists() {
        return Ok(false);
    }
    // Read-only: the replication feature is the replica's one writer.
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(replica, flags)?;
    let text: Option<Option<String>> = conn
        .query_row(
            "SELECT json_extract(payload, '$.text') FROM events
             WHERE kind = 'definition_loaded' ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(text.flatten().is_some_and(|t| enables(&t)))
}

/// Whether the definition `text` has [`FAMILY`] in `channels.enabled`.
fn enables(text: &str) -> bool {
    let Ok(table) = text.parse::<toml::Table>() else { return false };
    let enabled = table.get("channels").and_then(|c| c.get("enabled")).and_then(|e| e.as_array());
    enabled.is_some_and(|all| all.iter().any(|f| f.as_str() == Some(FAMILY)))
}

/// Checks `post`, then queues it on `db` (`fleet.db`) as an `inbound` row
/// of [`FAMILY`]. `replica` is the agent's replica file; `max_text` is
/// `daffy.fleet.dashboardMaxText`. A refusal writes nothing.
///
/// # Errors
///
/// SQLite failures of `fleet.db` or of the replica.
pub fn send(
    db: &Connection,
    replica: &Path,
    post: &Post<'_>,
    max_text: u64,
    now: Timestamp,
) -> Result<Result<i64, SendRefusal>> {
    if !enabled(replica)? {
        return Ok(Err(SendRefusal::NotEnabled { agent: post.agent.to_owned() }));
    }
    if !valid_msg_id(post.msg_id) {
        return Ok(Err(SendRefusal::BadMsgId));
    }
    if post.text.trim().is_empty() {
        return Ok(Err(SendRefusal::Empty));
    }
    let len = post.text.len();
    if u64::try_from(len).unwrap_or(u64::MAX) > max_text {
        return Ok(Err(SendRefusal::TooLong { len, max: max_text }));
    }
    let event = Event {
        msg_id: post.msg_id.to_owned(),
        text: post.text.to_owned(),
        user: post.user.id.clone(),
        email: post.user.email.clone(),
        sent_at: now,
    };
    Ok(Ok(inbound::enqueue(db, post.agent, FAMILY, &json!(event), now)?))
}

/// The JSON Schema of a `dashboard` item's `meta`.
#[must_use]
pub fn meta_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"user": {"type": "string"}},
        "required": ["user"],
        "additionalProperties": false
    })
}

/// The inbox item of a queued `event`: source `dashboard`, sender the
/// email (or the user id if the email is empty), dedupe key
/// `dashboard:<msg_id>`. The sender comes from fleetd's login, never from
/// the text.
///
/// # Errors
///
/// An event that is not an [`Event`], or has an empty `msg_id` or `user`.
pub fn item(event: &Value) -> std::result::Result<InboxItem, String> {
    let e = Event::deserialize(event).map_err(|e| format!("the dashboard event: {e}"))?;
    if e.msg_id.is_empty() || e.user.is_empty() {
        return Err("the dashboard event has no msg_id or no user".into());
    }
    let sender = if e.email.is_empty() { e.user.clone() } else { e.email };
    Ok(InboxItem {
        source: Source::new(FAMILY),
        sender: Some(sender),
        sent_at: e.sent_at,
        dedupe_key: format!("{FAMILY}:{}", e.msg_id),
        body: e.text,
        meta: json!({"user": e.user}),
        ambient: false,
    })
}

#[cfg(test)]
mod tests;
