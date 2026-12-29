//! Chat's names: a room's slug, a message's id, a blob's hash, a send's key
//! and the conversation a message belongs to.
//!
//! Each type parses its one rule and holds nothing outside it, so a value
//! that exists is one fleetd can serve and store: a [`RoomId`] is a slug the
//! web UI reaches at `/chat/rooms/<room>`, a [`BlobHash`] names bytes in
//! `chat_blobs`, and a [`Conversation`] is the key that `chat_messages` and
//! `chat_reads` hold.

use std::fmt;

use serde::{Serialize, Serializer};

use super::policy::{RoomRefused, SendRefused};
use crate::Hash;
use crate::fleet::AgentName;

/// The key prefix of a DM: `dm/<agent>`.
const DM_KEY: &str = "dm/";

/// The key prefix of a room: `room/<slug>`.
const ROOM_KEY: &str = "room/";

/// The slug `dm` itself, which a room may not take: a DM's key starts with
/// it.
const DM: &str = "dm";

/// The most bytes of a room's slug.
pub const MAX_ROOM_SLUG: usize = 64;

/// The most bytes of a send's idempotency key.
pub const MAX_KEY_BYTES: usize = 200;

/// The hex characters of a blob's hash.
const HEX: usize = 64;

/// A stored message's id: `chat_messages.id`, and the number the web UI
/// links a message by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct MessageId(pub i64);

impl fmt::Display for MessageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A room's slug: `[a-z0-9-]+`, at most [`MAX_ROOM_SLUG`] bytes, and never
/// `dm`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RoomId(String);

impl RoomId {
    /// Whether `slug` can name a room: one or more of `a-z`, `0-9` and `-`,
    /// at most [`MAX_ROOM_SLUG`] bytes, and not `dm`.
    #[must_use]
    pub fn is_valid(slug: &str) -> bool {
        !slug.is_empty()
            && slug.len() <= MAX_ROOM_SLUG
            && slug != DM
            && slug.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    }

    /// `slug` as a room's id.
    ///
    /// # Errors
    ///
    /// [`RoomRefused::InvalidSlug`] when [`RoomId::is_valid`] is false.
    pub fn parse(slug: &str) -> Result<Self, RoomRefused> {
        if Self::is_valid(slug) { Ok(Self(slug.to_owned())) } else { Err(RoomRefused::InvalidSlug) }
    }

    /// The slug.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RoomId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The hash of a stored blob: the 64 lowercase hex characters of its
/// SHA-256, which is its row in `chat_blobs` and its URL at
/// `/chat/blobs/<hash>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlobHash(String);

impl BlobHash {
    /// The hash of `bytes`.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(Hash::of(bytes).hex().to_owned())
    }

    /// `hash` as a blob's hash, if it is 64 lowercase hex characters.
    #[must_use]
    pub fn parse(hash: &str) -> Option<Self> {
        let hex = hash.len() == HEX && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        hex.then(|| Self(hash.to_owned()))
    }

    /// The 64 hex characters.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BlobHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for BlobHash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

/// A send's idempotency key: `<agent>/<epoch>/<step_id>` for an agent's
/// retry, a client's own key for an operator's. A second send with the same
/// key returns the first message's id and queues nothing (O22).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IdemKey(String);

impl IdemKey {
    /// `key` as a send's key, with ASCII whitespace trimmed.
    ///
    /// # Errors
    ///
    /// [`SendRefused::Empty`] for a blank key, and [`SendRefused::TooLong`]
    /// for one over [`MAX_KEY_BYTES`] bytes.
    pub fn parse(key: &str) -> Result<Self, SendRefused> {
        let key = key.trim();
        if key.is_empty() {
            return Err(SendRefused::Empty);
        }
        if key.len() > MAX_KEY_BYTES {
            return Err(SendRefused::TooLong);
        }
        Ok(Self(key.to_owned()))
    }

    /// The key.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for IdemKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a conversation happens: a 1:1 DM with one agent, or a room.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Conversation {
    /// `dm/<agent>`: the operator and one agent.
    Dm(AgentName),
    /// `room/<slug>`: every agent the room lists.
    Room(RoomId),
}

impl Conversation {
    /// The operator's DM with `agent`.
    #[must_use]
    pub fn dm(agent: AgentName) -> Self {
        Self::Dm(agent)
    }

    /// The room `room`.
    #[must_use]
    pub fn room(room: RoomId) -> Self {
        Self::Room(room)
    }

    /// The key `chat_messages.conversation` and `chat_reads.conversation`
    /// hold: `dm/<agent>` or `room/<slug>`.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::Dm(agent) => format!("{DM_KEY}{agent}"),
            Self::Room(room) => format!("{ROOM_KEY}{room}"),
        }
    }

    /// The conversation `key` names.
    #[must_use]
    pub fn parse(key: &str) -> Option<Self> {
        if let Some(agent) = key.strip_prefix(DM_KEY) {
            return AgentName::parse(agent).ok().map(Self::Dm);
        }
        let room = key.strip_prefix(ROOM_KEY)?;
        RoomId::parse(room).ok().map(Self::Room)
    }

    /// The room, if this is one.
    #[must_use]
    pub fn room_id(&self) -> Option<&RoomId> {
        match self {
            Self::Dm(_) => None,
            Self::Room(room) => Some(room),
        }
    }
}

impl fmt::Display for Conversation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.key())
    }
}

/// A message's target: a conversation, and the thread in it if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub conversation: Conversation,
    /// The thread's root message; `None` for the conversation's top level.
    pub thread: Option<MessageId>,
}

impl Place {
    /// The conversation's top level.
    #[must_use]
    pub fn top(conversation: Conversation) -> Self {
        Self { conversation, thread: None }
    }

    /// A reply in the thread whose root is `root`.
    #[must_use]
    pub fn in_thread(conversation: Conversation, root: MessageId) -> Self {
        Self { conversation, thread: Some(root) }
    }
}
