//! Chat's limits, its refusals, and who may write (`plans/web-chat`).
//!
//! One place for the numbers a message and an attachment obey, the two
//! questions every write asks first ([`may_post`] for a sender, and
//! [`check_attachments`] for the files), and the refusals a caller can act
//! on. Each refusal is a variant, never a text.

use serde::Serialize;

use super::route::Sender;
use super::types::BlobHash;
use crate::Timestamp;
use crate::fleet::AgentName;

/// The most attachments one message carries.
pub const MAX_ATTACHMENTS: usize = 10;

/// The most bytes of one attachment.
pub const MAX_BLOB_BYTES: u64 = 20 * 1024 * 1024;

/// The most bytes of a message's text.
pub const MAX_TEXT_BYTES: usize = 64 * 1024;

/// The sender the control socket posts as: the operator on the fleet VM.
const CONTROL: &str = "operator";

/// A message's text and the hashes of its attachments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageBody {
    pub text: String,
    pub blobs: Vec<BlobHash>,
}

impl MessageBody {
    /// `text` with no attachment.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self { text: text.into(), blobs: Vec::new() }
    }

    /// Whether there is nothing to send: a blank text and no attachment.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.blobs.is_empty()
    }

    /// Whether the text is over [`MAX_TEXT_BYTES`].
    #[must_use]
    pub fn is_too_long(&self) -> bool {
        self.text.len() > MAX_TEXT_BYTES
    }
}

/// A message's body as `chat_messages` holds it: live, or redacted in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredBody {
    Live(MessageBody),
    /// `body` is `NULL` and `blobs_json` is `[]`: an operator cleared them,
    /// and the row stays so its thread's replies keep their parent (O16).
    Redacted {
        by: String,
        at: Timestamp,
    },
}

/// What `chat_blobs` and an inbound item's `meta` say about one attachment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttachmentMeta {
    pub hash: BlobHash,
    pub name: String,
    pub mime: String,
    pub bytes: u64,
}

impl AttachmentMeta {
    /// How the web UI shows it.
    #[must_use]
    pub fn display(&self) -> BlobDisplay {
        blob_display(&self.mime)
    }
}

/// How the web UI shows an attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlobDisplay {
    /// `PNG`, `JPEG`, `GIF` and `WebP` render inline as an `<img>`.
    InlineImage,
    /// Every other type is a link that downloads.
    Download,
}

impl BlobDisplay {
    /// The wire and HTML form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InlineImage => "inline",
            Self::Download => "download",
        }
    }
}

/// How an attachment of `mime` renders: an image inline, every other type
/// as a download.
#[must_use]
pub fn blob_display(mime: &str) -> BlobDisplay {
    match mime {
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" => BlobDisplay::InlineImage,
        _ => BlobDisplay::Download,
    }
}

/// Checks a message's attachments before they are stored: at most
/// [`MAX_ATTACHMENTS`], of at most [`MAX_BLOB_BYTES`] each.
///
/// # Errors
///
/// [`AttachRefused::TooManyFiles`] for more than [`MAX_ATTACHMENTS`];
/// [`AttachRefused::TooLarge`] for one over [`MAX_BLOB_BYTES`].
pub fn check_attachments(sizes: &[u64]) -> Result<(), AttachRefused> {
    if sizes.len() > MAX_ATTACHMENTS {
        return Err(AttachRefused::TooManyFiles);
    }
    if sizes.iter().any(|&b| b > MAX_BLOB_BYTES) {
        return Err(AttachRefused::TooLarge);
    }
    Ok(())
}

/// Who writes to chat, verified by fleetd from the request's auth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatCaller {
    /// A dashboard operator, read-only or not (`fleetd/auth.md`, "Writes").
    Operator { id: String, read_only: bool },
    /// `daffy fleet send` on the fleet VM.
    ControlSocket,
    /// An agent over `/v1/chat/send`.
    Agent(AgentName),
    /// A bot or script over HTTP (`plans/self-hosted`'s `App`).
    ExternalApp { id: String, can_write: bool },
}

/// The sender `caller` posts as.
///
/// # Errors
///
/// [`SendRefused::ReadOnlyOperator`] for a read-only operator and for an app
/// without write.
pub fn may_post(caller: &ChatCaller) -> Result<Sender, SendRefused> {
    match caller {
        ChatCaller::Operator { read_only: true, .. }
        | ChatCaller::ExternalApp { can_write: false, .. } => Err(SendRefused::ReadOnlyOperator),
        ChatCaller::Operator { id, read_only: false } => Ok(Sender::Operator(id.clone())),
        ChatCaller::ControlSocket => Ok(Sender::Operator(CONTROL.to_owned())),
        ChatCaller::Agent(agent) => Ok(Sender::Agent(agent.clone())),
        ChatCaller::ExternalApp { id, can_write: true } => Ok(Sender::External(id.clone())),
    }
}

/// Why a send does not happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SendRefused {
    /// Chat is off for this agent or room.
    #[error("chat is disabled here")]
    ChannelDisabled,
    /// This caller may not write to that place.
    #[error("not an allowed address")]
    AddressNotAllowed,
    /// No such room, or no such thread root in that conversation.
    #[error("no such conversation or thread")]
    UnknownTarget,
    /// A blank text and no attachment.
    #[error("a message needs text or an attachment")]
    Empty,
    /// The text is over [`MAX_TEXT_BYTES`] bytes.
    #[error("the text is too long")]
    TooLong,
    /// An attachment: too many, too large, or not stored.
    #[error("{0}")]
    AttachmentRefused(AttachRefused),
    /// A read-only operator, or an app without write.
    #[error("read only")]
    ReadOnlyOperator,
}

impl From<AttachRefused> for SendRefused {
    fn from(e: AttachRefused) -> Self {
        Self::AttachmentRefused(e)
    }
}

/// Why an attachment is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AttachRefused {
    /// More than [`MAX_ATTACHMENTS`] in one message.
    #[error("too many attachments")]
    TooManyFiles,
    /// Over [`MAX_BLOB_BYTES`].
    #[error("an attachment is too large")]
    TooLarge,
    /// A type this channel cannot carry. Chat stores every type, so only
    /// another channel's send answers it.
    #[error("this type cannot be attached here")]
    UnsupportedType,
    /// A hash that is not in `chat_blobs`, or bytes that cannot be read.
    #[error("an attachment is missing or unreadable")]
    MissingOrUnreadable,
}

/// Why a room change does not happen.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RoomRefused {
    /// A slug outside `[a-z0-9-]+`, over [`MAX_ROOM_SLUG`](super::types::MAX_ROOM_SLUG)
    /// bytes, or `dm`.
    #[error("a room's name is [a-z0-9-]+, at most 64 bytes, and not 'dm'")]
    InvalidSlug,
    /// The room exists already.
    #[error("that room exists")]
    AlreadyExists,
    /// No such room.
    #[error("no such room")]
    UnknownRoom,
    /// A member name that cannot be an agent's.
    #[error("{name:?} is not an agent's name")]
    UnknownAgent { name: String },
    /// A read-only operator, or an app without write.
    #[error("read only")]
    ReadOnlyOperator,
}

/// Why a redaction does not happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RedactRefused {
    /// No message with that id.
    #[error("no such message")]
    UnknownMessage,
    /// A read-only operator, or a caller that is not an operator: an agent
    /// and an app never redact.
    #[error("read only")]
    ReadOnlyOperator,
}

/// The operator a redaction is by, or the refusal of one that may not
/// redact. The control socket is the operator on the fleet VM.
///
/// # Errors
///
/// [`RedactRefused::ReadOnlyOperator`] for a read-only operator, an agent
/// and an app.
pub(super) fn redactor(caller: &ChatCaller) -> Result<String, RedactRefused> {
    match caller {
        ChatCaller::Operator { id, read_only: false } => Ok(id.clone()),
        ChatCaller::ControlSocket => Ok(CONTROL.to_owned()),
        ChatCaller::Operator { read_only: true, .. }
        | ChatCaller::Agent(_)
        | ChatCaller::ExternalApp { .. } => Err(RedactRefused::ReadOnlyOperator),
    }
}
