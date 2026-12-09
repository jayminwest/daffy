//! `size()` (`core/context.md`, "Functions"): the token count of the next
//! request, from the `usage` of the last model step plus an estimate for
//! what the tail added after it.

use crate::Seq;
use crate::definition::Definition;
use crate::log::payloads::{Outcome, StepOutput};
use crate::log::{EventKind, Store};
use crate::provider::{estimate_messages, estimate_request};

use super::{FORK_SOURCE, Result, build, find_start, render_tail};

/// `size()`: the token count of the next request of the context at `head`.
/// `def` is the current definition: its `max_tokens` and
/// `provider.bytes_per_token`.
///
/// - The last `Ok` model step of this context (after the event that set
///   `head`, not a fork step) gives its
///   `usage`: input, cache read, cache write and output tokens. The output
///   is the assistant message that the next request holds.
/// - Each message that the tail renders after that step adds
///   [`estimate_messages`] of it: its JSON bytes, an image as
///   [`crate::provider::IMAGE_TOKENS`].
/// - With no such model step (the first request after a compaction), the
///   whole request is [`estimate_request`] of it.
///
/// Compaction's `should_compact` compares it with `compaction.compact_at`.
///
/// # Errors
///
/// As [`build`]: [`super::ContextError::NoPrefix`] when no event sets
/// `head`, a missing blob, log failures.
pub fn size(store: &Store, head: Seq, def: &Definition) -> Result<u64> {
    let provider = &def.provider;
    let tail = store.tail(head)?;
    let completed = find_start(store, &tail, head)?.seq();
    let last = tail.iter().enumerate().rev().find_map(|(i, e)| match &e.kind {
        EventKind::StepCompleted(c)
            if e.seq > completed
                && c.outcome == Outcome::Ok
                && !e.source.as_str().starts_with(FORK_SOURCE) =>
        {
            match &c.output {
                StepOutput::Model(r) => Some((i, r.usage.clone())),
                _ => None,
            }
        }
        _ => None,
    });
    let Some((i, u)) = last else {
        return Ok(estimate_request(&build(store, head, def.max_tokens)?, provider));
    };
    let used = u.input_tokens + u.cache_read_tokens + u.cache_write_tokens + u.output_tokens;
    let after = render_tail(store, &tail[i + 1..])?;
    Ok(used + estimate_messages(&after, provider))
}
