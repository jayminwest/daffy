//! Daffy's own chat (`plans/web-chat/src/lib.rs`): 1:1 DMs with an agent,
//! rooms of agents, threads inside them, and the `chat_*` tables of
//! `fleet.db` that hold every message.
//!
//! This module is the domain and the store; fleetd's routes and its web UI
//! are the IO (`crates/fleetd`), and agentd turns a queued item into an
//! inbox item.
//!
//! - The `route` function: who receives a message and whether it wakes them
//!   ([`Addressed`], [`Wake`]); [`room_delivery`] is one room member's
//!   verdict, and [`mentions`] reads the `@<agent>`, `@all` and `@everyone`
//!   of a text.
//! - [`post`]: one `fleet.db` transaction that stores the message and
//!   queues one `inbound` row per [`Delivery`], idempotent on an
//!   [`IdemKey`]; [`verify`] answers whether a key committed (O22).
//! - [`create_room`], [`set_room_members`], [`list_rooms`],
//!   [`room_members`]: the rooms and their agents.
//! - [`store_blob`], [`fetch_blob`]: content-addressed attachments, in
//!   `fleet.db` beside the messages, so a send and its files are one
//!   transaction.
//! - The `redact` function: an operator clears a message's text and its
//!   blobs and keeps the row, so thread parent references still hold (O16).
//! - [`mark_read`], [`unread_count`]: an operator's read cursor per
//!   conversation, and the web UI's badge.
//!
//! A read takes a [`FleetDb`](super::FleetDb) or its connection; a write
//! takes `&mut FleetDb` and commits in one transaction.

mod blobs;
mod messages;
mod policy;
mod reads;
mod redact;
mod rooms;
mod route;
mod types;

#[cfg(test)]
mod tests;

use super::Schema;

pub use blobs::{AttachError, fetch_blob, store_blob};
pub use messages::{Message, SendError, get_message, list_messages, post, posted_message, verify};
pub use policy::{
    AttachRefused, AttachmentMeta, BlobDisplay, ChatCaller, MAX_ATTACHMENTS, MAX_BLOB_BYTES,
    MAX_TEXT_BYTES, MessageBody, RedactRefused, RoomRefused, SendRefused, StoredBody, blob_display,
    check_attachments, may_post,
};
pub use reads::{mark_read, unread_count};
pub use redact::{RedactError, redact};
pub use rooms::{RoomError, create_room, list_rooms, room_members, set_room_members};
pub use route::{
    Addressed, Delivery, Mentions, RoomContext, Sender, Wake, mentions, room_delivery, route,
};
pub use types::{
    BlobHash, Conversation, IdemKey, MAX_KEY_BYTES, MAX_ROOM_SLUG, MessageId, Place, RoomId,
};

/// The `inbound` family of a chat item.
pub const FAMILY: &str = "web";

/// The chat feature's tables: rooms and their agents, messages and their
/// threads, blobs and read cursors.
///
/// `chat_messages` and `chat_blobs` are here, in `fleet.db`, so a message and
/// the `inbound` rows it queues commit together (option A of
/// `plans/web-chat`).
pub const SCHEMA: Schema = Schema {
    feature: "chat",
    migrations: &[
        // 1: the five tables of `plans/web-chat`: a room's slug and agents,
        // every message with its thread and its idempotency key, the
        // content-addressed blobs, and each operator's read cursor.
        "CREATE TABLE chat_rooms (
           slug       TEXT PRIMARY KEY,
           created_at INTEGER NOT NULL
         );
         CREATE TABLE chat_members (
           room  TEXT NOT NULL REFERENCES chat_rooms(slug) ON DELETE CASCADE,
           agent TEXT NOT NULL,
           PRIMARY KEY (room, agent)
         );
         CREATE TABLE chat_messages (
           id           INTEGER PRIMARY KEY AUTOINCREMENT,
           conversation TEXT    NOT NULL,
           thread_id    INTEGER REFERENCES chat_messages(id),
           sender_kind  TEXT    NOT NULL,
           sender_id    TEXT    NOT NULL,
           body         TEXT,
           blobs_json   TEXT    NOT NULL,
           idem_key     TEXT UNIQUE,
           created_at   INTEGER NOT NULL,
           redacted_by  TEXT,
           redacted_at  INTEGER
         );
         CREATE INDEX chat_messages_conversation ON chat_messages(conversation, id);
         CREATE INDEX chat_messages_thread ON chat_messages(conversation, thread_id, id);
         CREATE TABLE chat_blobs (
           hash       TEXT PRIMARY KEY,
           name       TEXT NOT NULL,
           mime       TEXT NOT NULL,
           bytes      INTEGER NOT NULL,
           data       BLOB NOT NULL,
           created_at INTEGER NOT NULL
         );
         CREATE TABLE chat_reads (
           operator        TEXT NOT NULL,
           conversation    TEXT NOT NULL,
           last_message_id INTEGER NOT NULL,
           PRIMARY KEY (operator, conversation)
         );",
    ],
};
