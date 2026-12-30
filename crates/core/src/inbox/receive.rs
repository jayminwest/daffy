//! `receive` and `wake_policy` (`core/inbox.md`, "Functions").

use crate::Seq;
use crate::definition::Definition;
use crate::hooks::{Hooks, Subject, Verdict};
use crate::log::payloads::{HookPoint, InboxItem, WakeDecided, WakeVerdict};
use crate::log::{Caps, EventKind, NewEvent, StepLink, Store};

use super::tables::find;
use super::{Inbox, InboxError, Result};

/// MVP `wake_policy` for an item that is not a `system` item: `Defer` for
/// an ambient item ("Ambient items"), else `Wake`.
#[must_use]
pub fn wake_policy(item: &InboxItem) -> WakeVerdict {
    if item.ambient { WakeVerdict::Defer } else { WakeVerdict::Wake }
}

/// The "wake" column of the system items table for the event `cause`:
/// `Wake` for a `hook_verdict` with `continue` and for a mid-turn
/// `compaction_completed`, `Defer` for every other
/// event. A restart notice must not cost a model call.
#[must_use]
pub fn system_verdict(cause: Option<&EventKind>) -> WakeVerdict {
    match cause {
        Some(EventKind::HookVerdict(v)) if v.verdict == Verdict::Continue => WakeVerdict::Wake,
        Some(EventKind::CompactionCompleted(_)) => WakeVerdict::Wake,
        _ => WakeVerdict::Defer,
    }
}

/// The `allow_from` word that matches every item an adapter marks as from
/// a fleet agent (`meta.agent`, set from fleetd's data, never from text).
pub const AGENTS: &str = "agents";

/// Whether `entry` of `allow_from` matches `sender` of `item`: the whole
/// sender, its id part (`U0123` of `U0123 (Ada)`), or [`AGENTS`].
fn allows(entry: &str, sender: &str, item: &InboxItem) -> bool {
    let id = sender.split_once(" (").map_or(sender, |(id, _)| id);
    entry == sender || entry == id || (entry == AGENTS && is_agent(item))
}

/// Whether `item` is from a fleet agent: a channel adapter's `meta.agent` (its
/// bot map, kept for historical items) or a `web` item's `meta.sender_kind`
/// (`agentd/channels/web.md`, "Meta").
fn is_agent(item: &InboxItem) -> bool {
    item.meta.get("agent").is_some_and(serde_json::Value::is_string)
        || item.meta.get("sender_kind").and_then(serde_json::Value::as_str) == Some("agent")
}

/// `sender <sender> is not in channels.<family>.allow_from`, or `None` when
/// the family has no `allow_from` or the sender is in it.
fn not_allowed(def: &Definition, item: &InboxItem) -> Option<String> {
    let family = item.source.family();
    let allow = def.channels.allow_from(family)?;
    let sender = item.sender.as_deref();
    if sender.is_some_and(|s| allow.iter().any(|a| allows(a, s, item))) {
        return None;
    }
    let family = if family == "chat" { "web" } else { family };
    Some(format!("sender {} is not in channels.{family}.allow_from", sender.unwrap_or("(none)")))
}

impl Inbox {
    /// Receives one item from outside the agent's own steps (`core/inbox.md`,
    /// `receive`). A duplicate `(source, dedupe_key)` returns the first
    /// item's seq and appends nothing. The caller sends a receipt only after
    /// this returns (R15).
    ///
    /// The `on_receive` hooks run outside any transaction; the item, the
    /// `hook_verdict` events and `wake_decided` then commit together.
    ///
    /// # Errors
    ///
    /// [`InboxError::UnknownSource`], [`InboxError::SystemSource`] or
    /// [`InboxError::NoDedupeKey`] with no event; file and log failures.
    pub fn receive(
        &self,
        store: &mut Store,
        def: &Definition,
        hooks: &Hooks,
        mut item: InboxItem,
    ) -> Result<Seq> {
        if !item.source.is_item() {
            return Err(InboxError::UnknownSource { given: item.source.to_string() });
        }
        if item.source.family() == "system" {
            return Err(InboxError::SystemSource);
        }
        if item.dedupe_key.is_empty() {
            return Err(InboxError::NoDedupeKey { given: item.source.to_string() });
        }
        if let Some(first) = find(store.db(), &item.source, &item.dedupe_key)? {
            return Ok(first);
        }
        item.body = self.outputs.cap_item(&item.dedupe_key, item.body, Caps::new(&def.limits))?;
        let (verdict, reason, verdicts) = if let Some(reason) = not_allowed(def, &item) {
            (WakeVerdict::Drop, reason, Vec::new())
        } else {
            {
                let wake = wake_policy(&item);
                let subject = Subject::Item {
                    source: item.source.clone(),
                    item: serde_json::to_value(&item).unwrap_or_default(),
                    body: item.body.clone(),
                    wake,
                };
                let gate = hooks.run_gate(HookPoint::OnReceive, &subject);
                let by_hook = |v| {
                    (v, format!("hook {}: {}", gate.hook.as_deref().unwrap_or("?"), gate.reason))
                };
                let (verdict, reason) = match gate.verdict {
                    Verdict::Wake => by_hook(WakeVerdict::Wake),
                    Verdict::Defer => by_hook(WakeVerdict::Defer),
                    Verdict::Drop | Verdict::Block => by_hook(WakeVerdict::Drop),
                    _ => (wake, "wake_policy".to_owned()),
                };
                if let Some(body) = gate.output.clone() {
                    item.body = body;
                }
                (verdict, reason, gate.events(StepLink::None))
            }
        };
        let seq = store.transaction(|tx| {
            if let Some(first) = find(tx.db(), &item.source, &item.dedupe_key)? {
                return Ok(first);
            }
            let source = item.source.clone();
            let seq = tx.append(NewEvent::new(EventKind::InboxReceived(item)).source(source))?;
            for v in verdicts {
                tx.append(v)?;
            }
            tx.append(NewEvent::new(EventKind::WakeDecided(WakeDecided {
                item: seq,
                verdict,
                reason,
            })))?;
            Ok(seq)
        })?;
        Ok(seq)
    }
}
