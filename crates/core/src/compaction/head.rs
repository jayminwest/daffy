//! `choose_head(started)` and the checks on where a new context starts.

use std::collections::HashMap;

use crate::context::{self, ContextError, FORK_SOURCE};
use crate::definition::Definition;
use crate::log::payloads::{Outcome, Prefix, StepKind, StepOutput};
use crate::log::{Event, EventKind, Store};
use crate::provider::{IMAGE_TOKENS, estimate, sized};
use crate::{Seq, compaction::fork::tool_uses};

fn own(e: &Event) -> bool {
    !e.source.as_str().starts_with(FORK_SOURCE)
}

/// Whether a prefix of `def` differs from `old` in a field that ties the
/// context to one request: model, thinking, reasoning or `cache_ttl` (R17).
#[must_use]
pub fn switched(old: &Prefix, new: &Prefix) -> bool {
    old.model != new.model
        || old.thinking != new.thinking
        || old.reasoning != new.reasoning
        || old.cache_ttl != new.cache_ttl
}

/// The upstream a request on `head`'s model pins under `def`, when that
/// model is not `def.model`: the fork of a model switch (R17) runs on the
/// old model, so it pins the upstream the old model ran on, not the new
/// `provider.upstream`. A prefix from before `upstream` was recorded falls
/// back to `def.upstream_for`. `None` when the models match.
#[must_use]
pub fn old_upstream(def: &Definition, head: &Prefix) -> Option<String> {
    let model = head.model.0.as_str();
    (model != def.model)
        .then(|| head.upstream.clone().unwrap_or_else(|| def.upstream_for(model).to_owned()))
}

/// `choose_head(started)`: the earliest step boundary after `old_head` such
/// that the tail from it to `started` is not more than
/// `compaction.keep_tokens`, or `started` if no boundary fits.
///
/// A new tail starts with an envelope (an `inbox_delivered`), the only user
/// message that can open a request. It never starts on a `tool_result`, and
/// it never splits a `tool_use` from its result: a boundary that a tool step
/// spans (its model step before, its completion after) is not a candidate.
///
/// # Errors
///
/// A tool step with no `step_started`, a missing blob, log failures.
pub fn choose_head(
    store: &Store,
    old_head: Seq,
    started: Seq,
    def: &Definition,
) -> Result<Seq, ContextError> {
    let events: Vec<Event> =
        store.read(old_head.next()..started)?.into_iter().filter(own).collect();
    // Rendered bytes (images as IMAGE_TOKENS, not base64) of each event, then
    // the suffix sums. One pass over the
    // tail's tool calls serves every event, not one store read per completion.
    let rendered = context::render_each(store, &events)?;
    let sizes: Vec<(u64, u64)> = rendered.iter().map(|msgs| sized(msgs)).collect();
    let mut suffix = vec![(0u64, 0u64); events.len() + 1];
    for i in (0..events.len()).rev() {
        let (bytes, images) = suffix[i + 1];
        suffix[i] = (bytes.saturating_add(sizes[i].0), images.saturating_add(sizes[i].1));
    }
    let spans = spans(store, &events)?;
    let keep = def.compaction.keep_tokens;
    for (i, e) in events.iter().enumerate() {
        if !matches!(e.kind, EventKind::InboxDelivered(_)) {
            continue;
        }
        let cut = Seq(e.seq.get() - 1);
        if spans.iter().any(|&(model, done)| model <= cut && done > cut) {
            continue;
        }
        let (bytes, images) = suffix[i];
        if estimate(bytes, &def.provider).saturating_add(images.saturating_mul(IMAGE_TOKENS))
            <= keep
        {
            return Ok(cut);
        }
    }
    Ok(started)
}

/// `(model step, completion seq)` of every tool step that completes in
/// `events`.
fn spans(store: &Store, events: &[Event]) -> Result<Vec<(Seq, Seq)>, ContextError> {
    let mut model_of: HashMap<Seq, Seq> = HashMap::new();
    let mut out = Vec::new();
    for e in events {
        match &e.kind {
            EventKind::StepStarted(s) => {
                if let (StepKind::Tool { call, .. }, Some(id)) = (&s.kind, e.step_id) {
                    model_of.insert(id, call.model_step);
                }
            }
            EventKind::StepCompleted(c) if matches!(c.output, StepOutput::Tool(_)) => {
                let id = e.step_id.unwrap_or(e.seq);
                let model = match model_of.get(&id) {
                    Some(m) => *m,
                    None => match store.read(id..=id)?.pop().map(|s| s.kind) {
                        Some(EventKind::StepStarted(s)) => match s.kind {
                            StepKind::Tool { call, .. } => call.model_step,
                            StepKind::Model => id,
                        },
                        _ => return Err(ContextError::NoToolCall { seq: e.seq, step_id: id }),
                    },
                };
                out.push((model, e.seq));
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Whether the agent was in the middle of a turn at `started`: its last
/// own step after `old_head` is a tool step, a model step with tool calls,
/// or a model step that did not end `Ok` (the loop calls the model again).
///
/// # Errors
///
/// Log failures.
pub(super) fn mid_turn(store: &Store, old_head: Seq, started: Seq) -> crate::log::Result<bool> {
    let events = store.read(old_head.next()..started)?;
    let mut last: Option<(Seq, bool)> = None;
    let mut model_out: Option<(Outcome, bool)> = None;
    for e in events.iter().filter(|e| own(e)) {
        match &e.kind {
            EventKind::StepStarted(s) if e.step_id == Some(e.seq) => {
                last = Some((e.seq, matches!(s.kind, StepKind::Tool { .. })));
                model_out = None;
            }
            EventKind::StepCompleted(c) if last.is_some_and(|(id, _)| e.step_id == Some(id)) => {
                let calls = match &c.output {
                    StepOutput::Model(r) => !tool_uses(Seq(0), &r.content).is_empty(),
                    _ => false,
                };
                model_out = Some((c.outcome, calls));
            }
            _ => {}
        }
    }
    Ok(match (last, model_out) {
        (None, _) => false,
        (Some((_, true)), _) | (Some(_), None) => true,
        (Some(_), Some((outcome, calls))) => outcome != Outcome::Ok || calls,
    })
}

/// Whether any own step starts after `head`.
pub(super) fn has_steps(events: &[Event]) -> bool {
    events.iter().any(|e| own(e) && matches!(e.kind, EventKind::StepStarted(_)))
}
