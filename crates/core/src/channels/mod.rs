//! Channels (`spec/core/channels.md`): one adapter per medium (`cli`,
//! `agent`, `slack`, `dashboard`) behind one [`Channel`] contract, and the
//! one `send` tool that reaches all of them.
//!
//! - [`Address`]: `<family>[:<detail>[/<thread>]]` or `operator`.
//! - [`Router`]: every adapter of the binary and the channel fields of the
//!   loaded definition. [`Router::resolve`] maps `operator`, checks
//!   "Allowed addresses" and finds the enabled adapter; [`Router::send`] and
//!   [`Router::verify`] call the adapter with the step's [`IdemKey`].
//!   [`Router::start_all`] starts the inbound sides.
//! - [`add_tool`]: registers [`SendTool`] (policy `Verify`).
//! - [`Downtime`]: when an inbound side is down for `channels.down_alert`,
//!   the `channel_down` alert, once per outage.
//! - [`contract`]: the contract test suite that every adapter runs against a
//!   fake of its medium.
//!
//! Only an adapter knows its medium: nothing here branches on a family.

mod address;
pub mod contract;
mod down;
mod router;
mod tool;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::definition::Definition;
use crate::hooks::Hooks;
use crate::inbox::{self, Inbox};
use crate::log::payloads::InboxItem;
use crate::log::{LogError, Store};
use crate::{Seq, Timestamp};

pub use crate::step::IdemKey;
pub use address::{Address, AddressError};
pub use down::Downtime;
pub use router::Router;
pub use tool::{SendTool, add_tool};

/// The most files one `send` attaches.
pub const MAX_FILES: usize = 10;

/// The largest file, in bytes, that `send` attaches: 20 MB. An adapter
/// may hold the bytes in memory while it uploads them.
pub const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;

/// One message that `send` hands to an adapter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outgoing {
    pub text: String,
    /// The files to attach, checked by the router: at most [`MAX_FILES`],
    /// each a regular file of at most [`MAX_FILE_BYTES`]. Always empty for
    /// an adapter whose [`Channel::files`] is false.
    pub files: Vec<Attachment>,
}

impl Outgoing {
    /// A message with no files.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self { text: text.into(), files: Vec::new() }
    }
}

/// One file of a `send`, on the agent's VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// The path as the tool resolved it: a relative input resolves against
    /// `tools.workdir`.
    pub path: PathBuf,
    /// The file name the medium shows: the last component of `path`.
    pub name: String,
    /// The size in bytes when the router checked it.
    pub len: u64,
}

/// The medium's id of a sent message, shown in the `send` output.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SentId(pub String);

/// An adapter failure. The text is the adapter's message; the model sees it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct AdapterError(pub String);

/// Whether a message with an idempotency key exists on the medium.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyResult {
    /// It exists, with this id.
    Happened(SentId),
    /// It does not exist: safe to send again.
    NotHappened,
    /// The medium cannot tell.
    CannotTell,
}

/// Where an adapter's inbound side puts each item: [`Inbox::receive`]. The
/// adapter sends its receipt to the medium only after this returns (R15).
pub trait InboxHandle: Send + Sync {
    /// Receives `item`; a duplicate gives the first item's seq.
    ///
    /// # Errors
    ///
    /// As [`Inbox::receive`].
    fn receive(&self, item: InboxItem) -> inbox::Result<Seq>;
}

/// The adapter contract (`core/channels.md`, "Adapter contract"). An
/// adapter must give every inbound item a dedupe key and the medium's
/// `sender`, put the reply address in its source, make `send` safe to retry
/// (the medium dedupes by key, or `verify` can tell), hold no credential,
/// and pass [`contract::run`].
pub trait Channel: Send + Sync {
    /// The family this adapter serves, for example `cli`.
    fn family(&self) -> &'static str;

    /// The family of the addresses this adapter serves, when it differs
    /// from [`Channel::family`]: `web` serves the `chat` addresses
    /// (`agentd/channels/web.md`, "Addresses"). Default: [`Channel::family`].
    fn address_family(&self) -> &'static str {
        self.family()
    }

    /// Starts the inbound side, which calls `inbox` for each message.
    ///
    /// # Errors
    ///
    /// The adapter's message when it cannot start.
    fn start(&self, inbox: Arc<dyn InboxHandle>) -> Result<(), AdapterError>;

    /// Sends `msg` to `to` (an address of this family). Called again with
    /// the same `key` only after [`Channel::verify`] gave `NotHappened`,
    /// or when the medium dedupes by `key`.
    ///
    /// # Errors
    ///
    /// The adapter's message, for example for a thread on a family with no
    /// threads.
    fn send(&self, to: &Address, msg: &Outgoing, key: &IdemKey) -> Result<SentId, AdapterError>;

    /// Whether the message of `key`, sent to `to`, exists on the medium.
    /// `started` is when its step first started (`step_started` of the
    /// key's step), if the log has it: a medium that searches its history
    /// starts there.
    fn verify(&self, to: &Address, key: &IdemKey, started: Option<Timestamp>) -> VerifyResult;

    /// The JSON Schema of this family's inbox item `meta`.
    fn meta_schema(&self) -> Value;

    /// The largest text, in bytes, that `send` accepts.
    fn max_text(&self) -> usize;

    /// Whether `send` can attach files ([`Outgoing::files`]). Default: no,
    /// and the router rejects a `send` with files before any adapter call.
    fn files(&self) -> bool {
        false
    }
}

/// A [`Channel`] failure that `send` reports. Each message names the fix.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ChannelError {
    #[error(transparent)]
    Address(#[from] AddressError),
    /// The family is not in `channels.enabled`.
    #[error("channel {family} is not enabled. Enabled: {enabled}")]
    NotEnabled { family: String, enabled: String },
    /// The family is enabled but this binary has no adapter for it.
    #[error("channel {family} has no adapter in this binary. Adapters: {adapters}")]
    NoAdapter { family: String, adapters: String },
    /// `operator` with no `operator.address`.
    #[error("no operator address. Send to one of: {addresses}")]
    NoOperator { addresses: String },
    /// Not `operator`, not in `channels.send_to`, not a delivered source.
    #[error(
        "{address} is not an allowed address. Allowed: {allowed}. To allow it, the operator adds it to channels.send_to."
    )]
    NotAllowed { address: String, allowed: String },
    /// A child's `send` that its kind refuses (`core/children.md`, "Permit").
    #[error("{0}")]
    Refused(String),
    /// The text is over the adapter's `max_text`.
    #[error(
        "the text is {len} bytes, over the limit of {max} bytes for {family}. Send it in parts of at most {max} bytes."
    )]
    TooLong { family: String, len: usize, max: usize },
    /// `files` on a family whose adapter takes none.
    #[error("files are not supported on {family}. Send the text without files.")]
    NoFiles { family: String },
    /// A file of `files` that cannot be attached: too many, missing, not a
    /// regular file, or too large. The text names the file and the fix.
    #[error("{0}")]
    File(String),
    /// Two adapters of one family.
    #[error("channel {family} already has an adapter")]
    Duplicate { family: String },
    /// The adapter's own failure.
    #[error(transparent)]
    Adapter(#[from] AdapterError),
    #[error(transparent)]
    Log(#[from] LogError),
}

impl ChannelError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Address(_) | Self::TooLong { .. } | Self::NoFiles { .. } | Self::File(_) => {
                "invalid"
            }
            Self::NotEnabled { .. } | Self::NoAdapter { .. } | Self::NoOperator { .. } => "config",
            Self::NotAllowed { .. } | Self::Refused(_) => "not_allowed",
            Self::Duplicate { .. } => "conflict",
            Self::Adapter(_) => "adapter",
            Self::Log(e) => e.code(),
        }
    }
}

/// An [`InboxHandle`] over a shared [`Store`]: the inbox, the definition and
/// the hooks that `receive` uses. Tests and simple front ends use it; agentd
/// may route receives through its writer instead.
pub struct StoreInbox {
    pub store: Arc<Mutex<Store>>,
    pub inbox: Inbox,
    pub def: Definition,
    pub hooks: Hooks,
}

impl InboxHandle for StoreInbox {
    fn receive(&self, item: InboxItem) -> inbox::Result<Seq> {
        let mut store = self
            .store
            .lock()
            .map_err(|_| LogError::Storage { detail: "the store lock is poisoned".into() })?;
        self.inbox.receive(&mut store, &self.def, &self.hooks, item)
    }
}

#[cfg(test)]
mod tests;
