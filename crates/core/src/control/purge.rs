//! The `purge` op (`agentd/channels/cli.md`, `core/log.md`, "Purge", O16):
//! [`Store::purge`] with the checks and the answer of the socket. No
//! message holds the match text: it is the secret.

use std::ops::Bound;

use serde::{Deserialize, Serialize};

use crate::Seq;
pub use crate::log::PurgeError;
use crate::log::{EventKind, Store};

/// The answer of `purge`: the `events_purged` event and how many events
/// it rewrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Purged {
    pub seq: Seq,
    pub events: u64,
}

/// Purges `needle` from every event before the head ([`Store::purge`]).
///
/// # Errors
///
/// [`PurgeError::EmptyMatch`] and [`PurgeError::NoReason`];
/// [`PurgeError::InTail`] when only the tail holds the text,
/// [`PurgeError::Absent`] when no event does, [`PurgeError::Structure`]
/// when the log's schema also holds it; log failures. Nothing changes on
/// an error.
pub fn purge(store: &mut Store, needle: &str, reason: &str) -> Result<Purged, PurgeError> {
    if needle.is_empty() {
        return Err(PurgeError::EmptyMatch);
    }
    if reason.trim().is_empty() {
        return Err(PurgeError::NoReason);
    }
    let Some(seq) = store.purge(needle, reason)? else {
        return Err(if store.in_tail(needle)? { PurgeError::InTail } else { PurgeError::Absent });
    };
    let event = store.read((Bound::Included(seq), Bound::Included(seq)))?.pop();
    let rewritten = match event.map(|e| e.kind) {
        Some(EventKind::EventsPurged(p)) => p.seqs.len(),
        _ => 0,
    };
    let events = u64::try_from(rewritten).unwrap_or(u64::MAX);
    Ok(Purged { seq, events })
}
