//! Chat's refusals as answers (`fleetd/chat.md`, "Failures"): one stable
//! code, the status of that code, and the hint a caller can act on. A
//! refusal names what refused it and what to do, never a bare status.

use axum::http::StatusCode;
use axum::response::Response;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::AgentName;
use daffy_core::fleet::chat::{
    AttachError, AttachRefused, MAX_ATTACHMENTS, MAX_BLOB_BYTES, MAX_TEXT_BYTES, MessageId,
    RedactError, RedactRefused, RoomError, RoomRefused, RoomId, SendError, SendRefused,
};

use crate::http;

/// The answer of `e`, with the status of its code.
pub(super) fn body(e: &ErrorBody) -> Response {
    http::error(status(&e.code), e)
}

/// The status of a chat error code: a code this module does not know is a
/// failure of `fleet.db`, never a caller's mistake.
fn status(code: &str) -> StatusCode {
    match code {
        "not_found" | "unknown_room" | "unknown_thread" | "unknown_message" => {
            StatusCode::NOT_FOUND
        }
        "already_exists" | "channel_disabled" => StatusCode::CONFLICT,
        "read_only" | "address_not_allowed" => StatusCode::FORBIDDEN,
        "empty" | "too_long" | "invalid" | "attachment_refused" | "unknown_agent" => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// A send's refusal as its body.
pub(super) fn send_error(e: &SendError) -> ErrorBody {
    match e {
        SendError::Refused(r) => send_refused(r),
        SendError::Db(e) => crate::fleet::error_body(e),
    }
}

/// `r` as an error body.
pub(super) fn send_refused(r: &SendRefused) -> ErrorBody {
    match r {
        SendRefused::Empty => {
            ErrorBody::new("empty", "the message is empty. Write something.", None)
        }
        SendRefused::TooLong => ErrorBody::new(
            "too_long",
            format!("the message is over the limit of {MAX_TEXT_BYTES} bytes."),
            Some(format!("the limit is chat.max_text, {MAX_TEXT_BYTES} bytes")),
        ),
        SendRefused::UnknownTarget => ErrorBody::new(
            "unknown_thread",
            "there is no such conversation or thread.",
            Some("list the rooms with 'daffy fleet send --help'".to_owned()),
        ),
        SendRefused::AddressNotAllowed => ErrorBody::new(
            "address_not_allowed",
            "this caller may not post there.",
            Some("an agent posts to its own DM and to the rooms it is in".to_owned()),
        ),
        SendRefused::ChannelDisabled => ErrorBody::new(
            "channel_disabled",
            "chat is not enabled here.",
            Some("add \"web\" to channels.enabled in the definition".to_owned()),
        ),
        SendRefused::ReadOnlyOperator => ErrorBody::new(
            "read_only",
            "a read-only operator cannot post.",
            Some("ask the operator to list your id without \" ro\"".to_owned()),
        ),
        SendRefused::AttachmentRefused(a) => attach_refused(a),
    }
}

/// A stored attachment's refusal as its body.
pub(super) fn attach_error(e: &AttachError) -> ErrorBody {
    match e {
        AttachError::Send(e) => send_refused(e),
        AttachError::Refused(e) => attach_refused(e),
        AttachError::Db(e) => crate::fleet::error_body(e),
    }
}

/// `a` as an error body.
pub(super) fn attach_refused(a: &AttachRefused) -> ErrorBody {
    match a {
        AttachRefused::TooManyFiles => ErrorBody::new(
            "attachment_refused",
            format!("too many attachments: the limit is {MAX_ATTACHMENTS} files."),
            Some("send fewer files, or their text".to_owned()),
        ),
        AttachRefused::TooLarge => ErrorBody::new(
            "attachment_refused",
            format!("an attachment is too large: the limit is {MAX_BLOB_BYTES} bytes each."),
            Some("send a smaller file".to_owned()),
        ),
        AttachRefused::UnsupportedType => ErrorBody::new(
            "attachment_refused",
            "cannot tell the type of that file.",
            Some("give the file its extension, or send the text without it".to_owned()),
        ),
        AttachRefused::MissingOrUnreadable => ErrorBody::new(
            "attachment_refused",
            "an attachment is missing: upload it before the message that names it.",
            None,
        ),
    }
}

/// `hash` is no blob's hash.
pub(super) fn attachment(hash: &str) -> ErrorBody {
    ErrorBody::new(
        "attachment_refused",
        format!("{hash:?} is not a stored attachment's hash."),
        Some("upload the file first: POST /v1/chat/blob, or /chat/<conv>/blob".to_owned()),
    )
}

/// A place that names no conversation.
pub(super) fn invalid_place(conv: &str) -> ErrorBody {
    ErrorBody::new(
        "invalid",
        format!("{conv:?} is no conversation: write dm/<agent> or room/<slug>."),
        None,
    )
}

/// There is no room `name`, with every room for the hint.
pub(super) fn no_room(name: &str, rooms: &[RoomId]) -> ErrorBody {
    ErrorBody::new(
        "unknown_room",
        format!("there is no room {name}."),
        Some(format!("rooms: {}", list(rooms))),
    )
}

/// There is no thread `root` in `conv`.
pub(super) fn no_thread(conv: &str, root: Option<MessageId>) -> ErrorBody {
    let root = root.map_or_else(|| "that".to_owned(), |id| id.to_string());
    ErrorBody::new(
        "unknown_thread",
        format!("there is no thread {root} in {conv}."),
        Some("a thread's root is a top-level message of the same conversation".to_owned()),
    )
}

/// `key` is not a room the caller's agent may post to.
pub(super) fn not_member(key: &str, rooms: &[RoomId]) -> ErrorBody {
    ErrorBody::new(
        "address_not_allowed",
        format!("the agent is not a member of {key}."),
        Some(format!("the rooms it may post to: {}", list(rooms))),
    )
}

/// There is no message `id`.
pub(super) fn no_message(id: MessageId) -> ErrorBody {
    ErrorBody::new("unknown_message", format!("there is no message {id}."), None)
}

/// There is no agent `name`.
pub(super) fn no_agent(name: &str) -> ErrorBody {
    ErrorBody::new(
        "not_found",
        format!("there is no agent {name}."),
        Some("add the agent with 'daffy def add' first".to_owned()),
    )
}

/// A room change's refusal as its body.
pub(super) fn room_error(e: &RoomError) -> ErrorBody {
    match e {
        RoomError::Refused(r) => room_refused(r),
        RoomError::Db(e) => crate::fleet::error_body(e),
    }
}

/// `r` as an error body.
pub(super) fn room_refused(r: &RoomRefused) -> ErrorBody {
    match r {
        RoomRefused::InvalidSlug => ErrorBody::new(
            "invalid",
            "a room's name is one or more of a-z, 0-9 and -, and not 'dm'.",
            None,
        ),
        RoomRefused::AlreadyExists => {
            ErrorBody::new("already_exists", "that room exists already.", None)
        }
        RoomRefused::UnknownRoom => {
            ErrorBody::new("unknown_room", "there is no such room.", None)
        }
        RoomRefused::UnknownAgent { name } => ErrorBody::new(
            "unknown_agent",
            format!("{name:?} is no agent of the fleet."),
            Some("add the agent with 'daffy def add' first".to_owned()),
        ),
        RoomRefused::ReadOnlyOperator => ErrorBody::new(
            "read_only",
            "a read-only operator cannot change a room.",
            Some("ask the operator to list your id without \" ro\"".to_owned()),
        ),
    }
}

/// A redaction's refusal as its body.
pub(super) fn redact_error(e: &RedactError) -> ErrorBody {
    match e {
        RedactError::Refused(r) => redact_refused(r),
        RedactError::Db(e) => crate::fleet::error_body(e),
    }
}

/// `r` as an error body.
pub(super) fn redact_refused(r: &RedactRefused) -> ErrorBody {
    match r {
        RedactRefused::UnknownMessage => {
            ErrorBody::new("unknown_message", "there is no such message.", None)
        }
        RedactRefused::ReadOnlyOperator => ErrorBody::new(
            "read_only",
            "a read-only operator cannot redact.",
            Some("ask the operator to list your id without \" ro\"".to_owned()),
        ),
    }
}

/// The agents of a room list, or `none`.
pub(super) fn list(rooms: &[RoomId]) -> String {
    if rooms.is_empty() {
        return "none".to_owned();
    }
    let names: Vec<&str> = rooms.iter().map(RoomId::as_str).collect();
    names.join(", ")
}

/// The agents of `list`, or `none`: the hint of a redaction names them.
pub(super) fn agents(agents: &[AgentName]) -> String {
    if agents.is_empty() {
        return "none".to_owned();
    }
    let names: Vec<&str> = agents.iter().map(AgentName::as_str).collect();
    names.join(", ")
}
