//! When a compaction runs: `should_compact`, the `Idle` check, and the
//! emergency compaction of the operator.

use std::io::Write;

use super::fork::open;
use super::head::{has_steps, switched};
use super::{Direct, run_direct};
use crate::context::{self, ContextError, Render};
use crate::definition::Definition;
use crate::log::payloads::{CompactionCompleted, CompactionFailed, CompactionReason, Prefix};
use crate::log::{EventKind, NewEvent, Store};
use crate::provider::{Request, estimate_messages, estimate_request};
use crate::timefmt::{Zone, absolute};
use crate::{Seq, Timestamp};

/// `should_compact()`, at a step boundary before `inbox::deliver`. In this
/// order: `ModelSwitch` (`now`, the prefix of the definition in effect,
/// differs from the head's prefix in model, thinking, reasoning or
/// `cache_ttl`), `Operator` (`operator`: a `daffy compact` is pending),
/// `Threshold` (`context::size()` at `compaction.compact_at`, with a step in
/// the tail: a fresh context over the threshold has nothing to cut; see
/// [`rearm_at`] for a compaction that left the context over it).
///
/// # Errors
///
/// As [`context::size`].
pub fn should_compact(
    store: &Store,
    def: &Definition,
    now: &Prefix,
    operator: bool,
) -> Result<Option<CompactionReason>, ContextError> {
    let head = store.head()?;
    if switched(&context::start_at(store, head)?.prefix(), now) {
        return Ok(Some(CompactionReason::ModelSwitch));
    }
    if operator {
        return Ok(Some(CompactionReason::Operator));
    }
    if has_steps(&store.tail(head)?) && over_threshold(store, head, def)? {
        return Ok(Some(CompactionReason::Threshold));
    }
    Ok(None)
}

/// The `Threshold` test: `size()` at `compact_at`, and, when the compaction
/// that set `head` left the context at or over `compact_at`, at its
/// [`rearm_at`] point. Another compaction at once would leave the same
/// context: without this, a compaction would run after every step.
fn over_threshold(store: &Store, head: Seq, def: &Definition) -> Result<bool, ContextError> {
    let at = def.compaction.compact_at;
    let size = context::size(store, head, def)?;
    if size < at {
        return Ok(false);
    }
    let after = after_compaction(store, head, def)?;
    Ok(after < at || rearm_at(after, def).is_some_and(|r| size >= r))
}

/// Where `Threshold` fires again after a compaction that left the context
/// at `after` tokens, at or over `compaction.compact_at`: halfway from
/// `after` to `compaction.max_tokens`. The agent works in one half of the
/// room left; the next fork has the other half. `None` when `after` is at
/// or over `max_tokens`: no `Threshold` compaction until the next
/// compaction of another reason.
#[must_use]
pub fn rearm_at(after: u64, def: &Definition) -> Option<u64> {
    let max = def.compaction.max_tokens;
    (after < max).then(|| after + (max - after) / 2)
}

/// `context::size()` right after the event that set `head` (a
/// `compaction_completed`, or a subsession's seed): the estimate of the
/// request that the log up to that event builds (no model step has run on
/// it yet).
///
/// # Errors
///
/// As [`context::build`].
pub fn after_compaction(store: &Store, head: Seq, def: &Definition) -> Result<u64, ContextError> {
    let start = context::start_at(store, head)?.seq();
    let req = context::build_before(store, head, start.next(), def.max_tokens)?;
    Ok(tokens(&req, def))
}

/// [`after_compaction`] for a `compaction_completed` that is not in the log
/// yet: `completed` as if appended after the tail of its `new_head`.
pub(super) fn after_completion(
    store: &Store,
    completed: &CompactionCompleted,
    def: &Definition,
) -> Result<u64, ContextError> {
    let next = vec![EventKind::CompactionCompleted(completed.clone())];
    let req = context::build_with(store, completed.new_head, def.max_tokens, next)?;
    Ok(tokens(&req, def))
}

/// The estimate of `req`, as `context::size()` gives it with no model step.
fn tokens(req: &Request, def: &Definition) -> u64 {
    estimate_request(req, &def.provider)
}

/// The `Idle` check: when the loop is about to go idle, after the `on_idle`
/// hooks allow it, a tail of more than `compaction.idle_min_tokens` (R10:
/// compact before the cache expires, not after the next wake).
///
/// # Errors
///
/// As [`context::build`].
pub fn idle_due(store: &Store, def: &Definition) -> Result<bool, ContextError> {
    let head = store.head()?;
    let messages = context::build(store, head, def.max_tokens)?.messages;
    if messages.is_empty() {
        return Ok(false);
    }
    let tokens = estimate_messages(&messages, &def.provider);
    Ok(tokens > def.compaction.idle_min_tokens)
}

/// The fixed handoff of an emergency compaction.
#[must_use]
pub fn emergency_handoff(at: Timestamp, zone: &Zone, reason: &str) -> String {
    let reason = if reason.trim().is_empty() { "no reason given" } else { reason.trim() };
    format!(
        "emergency compaction by the operator at {}: {reason}. The earlier context is gone. Read state.md, and use search for earlier events.",
        absolute(at, zone)
    )
}

/// `daffy compact --emergency` (O20): an in-progress fork ends with
/// `compaction_failed`, then `run_direct(Emergency)` with the fixed
/// handoff. It does not resume a paused agent. Returns the new head; an
/// alert's line goes to `stderr`.
///
/// # Errors
///
/// As [`run_direct`].
pub fn emergency(
    store: &mut Store,
    prefix: impl Into<Render>,
    reason: &str,
    now: Timestamp,
    zone: &Zone,
    stderr: &mut dyn Write,
) -> crate::log::Result<Seq> {
    if let Some(o) = open(store)? {
        let failed = CompactionFailed {
            started: o.started,
            error: "ended by an emergency compaction".into(),
        };
        store.append(NewEvent::new(EventKind::CompactionFailed(failed)))?;
    }
    let handoff = emergency_handoff(now, zone, reason);
    run_direct(store, Direct::Emergency { handoff }, prefix, stderr)
}
