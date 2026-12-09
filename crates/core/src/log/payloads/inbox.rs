//! Inbox and timer payloads (`core/inbox.md`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::log::Source;
use crate::{Seq, Timestamp};

/// Event kind `inbox_received`. Its id is the `seq` of the event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxItem {
    /// Where it came from; also the reply address.
    pub source: Source,
    /// Who wrote it, set by the adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    /// When the source created it; the event `ts` is receipt time.
    pub sent_at: Timestamp,
    /// Set by the source.
    pub dedupe_key: String,
    /// The text the model sees.
    pub body: String,
    /// Schema set by the source family.
    pub meta: Value,
    /// No one sent it to the agent: it was in a conversation the agent is
    /// in ("Ambient items"). Absent in the log when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ambient: bool,
}

/// What the inbox does with an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeVerdict {
    Wake,
    Defer,
    Drop,
}

/// Event kind `wake_decided`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WakeDecided {
    pub item: Seq,
    pub verdict: WakeVerdict,
    pub reason: String,
}

/// Event kind `inbox_delivered`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxDelivered {
    /// In seq order.
    pub items: Vec<Seq>,
    /// The envelope's `now`; fixed at delivery.
    pub now: Timestamp,
    /// Items still pending after this envelope.
    pub more: u32,
    /// The rendered envelope; context sends it as is.
    pub text: String,
}

/// Event kind `timer_set`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimerSet {
    pub fire_at: Timestamp,
    /// A duration; whole days repeat on the calendar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<String>,
    /// Why the agent set it; shown when it fires.
    pub reason: String,
}

/// Event kind `timer_cancelled`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimerCancelled {
    /// The `timer_set` event.
    pub timer: Seq,
    pub reason: String,
}
