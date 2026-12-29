//! The bodies of `system` items (`core/inbox.md`, "System items"), one
//! function per row, so every caller writes the same words. The caller
//! passes the body to [`Tx::receive_system`](crate::log::Tx::receive_system)
//! in its event's transaction. An alert's body is its text; a file change's
//! body is agentd/files'.

use std::fmt::Write as _;
use std::time::Duration;

use crate::definition::{Definition, diff};
use crate::timefmt::{Zone, absolute, duration};
use crate::{Seq, Timestamp};

/// Definition fields in the request prefix: a change waits for compaction.
const PREFIX: &[&str] = &["identity", "role", "model", "thinking", "cache_ttl"];

/// `agentd_started`: `agentd restarted at <time> after <duration> down.`,
/// then `<n> steps were in flight.` if n > 0.
#[must_use]
pub fn agentd_started(at: Timestamp, down: Duration, in_flight: u32, zone: &Zone) -> String {
    let mut out =
        format!("agentd restarted at {} after {} down.", absolute(at, zone), duration(down));
    if in_flight > 0 {
        let _ = write!(out, " {in_flight} steps were in flight.");
    }
    out
}

/// The line the start's `system` item adds after a restore
/// (`agentd/replication.md`, "Restore"): the seqs that were lost.
#[must_use]
pub fn restored(epoch: u64, replicated_seq: Seq, agent_seq: Seq) -> String {
    let lost = if agent_seq > replicated_seq {
        format!("events {} to {} are lost", replicated_seq.next(), agent_seq)
    } else {
        "no event is lost".to_owned()
    };
    format!(
        "This log was restored from the fleetd replica (epoch {epoch}) up to seq \
         {replicated_seq}: {lost}. Their seqs are used again."
    )
}

fn names(list: &[&str]) -> String {
    if list.is_empty() { "none".into() } else { list.join(", ") }
}

/// `definition_loaded`: the changed fields, the tools that `tools.enabled`
/// enabled and disabled, and the prefix fields that wait for compaction.
/// `None` when no field changed.
#[must_use]
pub fn definition_loaded(version: &str, old: &Definition, new: &Definition) -> Option<String> {
    let changed = diff(old, new);
    if changed.is_empty() {
        return None;
    }
    let mut out = format!("definition changed to {version}: {}.", changed.join(", "));
    if old.tools.enabled != new.tools.enabled {
        let on: Vec<&str> = new
            .tools
            .enabled
            .iter()
            .filter(|t| !old.tools.enabled.contains(t))
            .map(String::as_str)
            .collect();
        let off: Vec<&str> = old
            .tools
            .enabled
            .iter()
            .filter(|t| !new.tools.enabled.contains(t))
            .map(String::as_str)
            .collect();
        let _ = write!(out, " Tools enabled: {}. Tools disabled: {}.", names(&on), names(&off));
    }
    let prefix: Vec<&str> = changed
        .iter()
        .map(String::as_str)
        .filter(|f| PREFIX.iter().any(|p| f == p || f.starts_with(&format!("{p}."))))
        .collect();
    if !prefix.is_empty() {
        let _ = write!(out, " {} take effect at the next compaction.", prefix.join(", "));
    }
    Some(out)
}

/// `hook_verdict` with `continue`: `hook <name>: <reason>`.
#[must_use]
pub fn hook_continue(hook: &str, reason: &str) -> String {
    format!("hook {hook}: {reason}")
}

/// `step_completed` of a `max_tokens` model step.
#[must_use]
pub fn max_tokens(n: u32) -> String {
    format!("your last response stopped at max_tokens ({n}).")
}

/// `step_completed` of a `refusal` model step (`core/provider.md`, "Stop
/// reasons"): the upstream model's own refusal, and nothing was sent.
#[must_use]
pub fn model_refused() -> String {
    "your last response stopped at refusal, and nothing was sent.".to_owned()
}

/// `compaction_completed` that moved the head past every step of a turn
/// in progress: wakes the agent to go on from its handoff.
#[must_use]
pub fn compacted_mid_turn(started: crate::Seq) -> String {
    format!(
        "compaction {started} moved the head in the middle of your turn. Go on from the handoff."
    )
}
