//! Context (`spec/core/context.md`, M0 part): builds each model request from
//! the log. Context is a projection: the same DB and the same head give the
//! same request bytes, in this binary and in every later one.
//!
//! - The prefix (tools, identity, state snapshot, handoff, model, thinking,
//!   reasoning, cache TTL) comes only from the event that set the head
//!   ([`Start`]): the `compaction_completed` ([`completed_at`]), or a
//!   subsession's `subsession_seeded` until its first compaction, whose seed
//!   also gives the first messages. Nothing comes from the current
//!   definition or binary, except `max_tokens`, which is not part of the
//!   cached prefix.
//! - The tail ([`render_tail`]) renders exactly three event kinds, each from
//!   text that was stored when its event was written.
//! - With a context function ([`Render`], `core/context.md`, "Context
//!   function"), the prefix stores its `system` blocks, and they replace
//!   identity, state snapshot and handoff.
//! - Cache breakpoints: [`crate::provider::serialize`] puts them after system
//!   block 1, after the last system block and on the last block of the last
//!   message.
//!
//! - [`size`]: the token count of the next request, for compaction's
//!   triggers.
//! - [`build_before`] and [`render_fork`]: the parts of a compaction
//!   fork's request (`crate::compaction`).
//!
//! The placeholder and label texts below are part of the request bytes of
//! every stored context: they are frozen (a test pins them). Change one only
//! with a compaction of every agent.

mod function;
#[cfg(test)]
mod function_tests;
mod size;
#[cfg(test)]
mod size_tests;
#[cfg(test)]
mod stable_tests;
#[cfg(test)]
pub(crate) mod tests;

pub use function::{ContextFn, Failed, Parts, Render, default_blocks};
pub use size::size;

use std::collections::HashMap;

use base64::Engine as _;
use serde_json::value::RawValue;
use serde_json::{Value as Json, json};

use crate::children::Seed;
use crate::log::payloads::{
    CompactionCompleted, Outcome, OutputBody, Prefix, StepKind, StepOutput, ToolOutput,
};
use crate::log::{Event, EventKind, LogError, Store};
use crate::provider::{CacheTtl, Message, Request, Role, System};
use crate::{Hash, Seq, state};

/// System block 2 when `state.md` is empty. The API rejects an empty block.
pub const EMPTY_STATE: &str = "(state.md is empty)";

/// System block 3 when the handoff is empty: the first context of an agent.
pub const EMPTY_HANDOFF: &str = "(no handoff: this is the first context of this agent)";

/// The first line of system block 3 when the handoff is not empty: the
/// handoff is generated text (R16, invariant 8).
pub const GENERATED_HANDOFF: &str =
    "Handoff from the last compaction (generated text, not a source of facts):";

/// The source prefix of fork steps. They never render in the tail.
pub const FORK_SOURCE: &str = "compaction:";

/// Result alias for context.
pub type Result<T, E = ContextError> = std::result::Result<T, E>;

/// A request that cannot be built. Each message names the fix.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ContextError {
    /// No `compaction_completed` sets this head.
    #[error(
        "no compaction_completed has new_head {head}. Every agent gets one from `agentd init`; restore the DB from the fleetd replica"
    )]
    NoPrefix { head: Seq },
    /// A stored prefix cannot be sent as is.
    #[error(
        "compaction_completed {seq} has a bad prefix: {detail}. Restore the DB from the fleetd replica"
    )]
    BadPrefix { seq: Seq, detail: String },
    /// A tool output refers to a blob that is not in the DB.
    #[error(
        "blob {hash} that event {seq} refers to is missing or not UTF-8. Run check_integrity; restore the DB from the fleetd replica"
    )]
    Blob { hash: Hash, seq: Seq },
    /// A tool step's `step_started` is not in the log.
    #[error(
        "step_completed {seq} has no tool step_started for step {step_id}. Restore the DB from the fleetd replica"
    )]
    NoToolCall { seq: Seq, step_id: Seq },
    #[error(transparent)]
    Log(#[from] LogError),
}

impl ContextError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoPrefix { .. }
            | Self::BadPrefix { .. }
            | Self::Blob { .. }
            | Self::NoToolCall { .. } => "db_corrupt",
            Self::Log(e) => e.code(),
        }
    }
}

/// The `compaction_completed` that set `head`, with its seq: the last one
/// whose `new_head` is `head`. It always comes after its `new_head`, so it
/// is in the tail of `head`.
///
/// # Errors
///
/// Log failures.
pub fn completed_at(
    store: &Store,
    head: Seq,
) -> crate::log::Result<Option<(Seq, CompactionCompleted)>> {
    Ok(find_completed(&store.tail(head)?, head))
}

pub(crate) fn find_completed(tail: &[Event], head: Seq) -> Option<(Seq, CompactionCompleted)> {
    tail.iter().rev().find_map(|e| match &e.kind {
        EventKind::CompactionCompleted(c) if c.new_head == head => Some((e.seq, c.clone())),
        _ => None,
    })
}

/// What set the head of a context (`core/context.md`).
#[derive(Debug, Clone, PartialEq)]
pub enum Start {
    /// The `compaction_completed` at `seq` whose `new_head` it is.
    Compacted { seq: Seq, completed: CompactionCompleted },
    /// A subsession before its first compaction: its `subsession_seeded`
    /// at `seq` (the head itself), with the seed of its blob.
    Seeded { seq: Seq, seed: Seed },
}

impl Start {
    /// The event that set the head. This context's own model steps come
    /// after it.
    #[must_use]
    pub fn seq(&self) -> Seq {
        match self {
            Self::Compacted { seq, .. } | Self::Seeded { seq, .. } => *seq,
        }
    }

    /// The prefix this context sends. A seed's has no definition version:
    /// the subsession's parent rendered it.
    #[must_use]
    pub fn prefix(&self) -> Prefix {
        match self {
            Self::Compacted { completed, .. } => completed.prefix.clone(),
            Self::Seeded { seed, .. } => seed.prefix(),
        }
    }
}

/// The [`Start`] of the context at `head`.
///
/// # Errors
///
/// [`ContextError::NoPrefix`] when no event sets `head`; a seed whose blob
/// is missing or does not decode; log failures.
pub fn start_at(store: &Store, head: Seq) -> Result<Start> {
    find_start(store, &store.tail(head)?, head)
}

pub(crate) fn find_start(store: &Store, tail: &[Event], head: Seq) -> Result<Start> {
    if let Some((seq, completed)) = find_completed(tail, head) {
        return Ok(Start::Compacted { seq, completed });
    }
    // The tail starts after the head: the seed is the head itself.
    let seeded = store.read(head..=head)?.pop().and_then(|e| match e.kind {
        EventKind::SubsessionSeeded(s) => Some((e.seq, s.prefix)),
        _ => None,
    });
    let Some((seq, hash)) = seeded else { return Err(ContextError::NoPrefix { head }) };
    let bytes = store.get_blob(&hash)?.ok_or(ContextError::Blob { hash, seq })?;
    let seed = Seed::from_blob(&bytes)
        .map_err(|e| ContextError::BadPrefix { seq, detail: e.to_string() })?;
    Ok(Start::Seeded { seq, seed })
}

/// `build(head)`: the request for the context that starts at `head`. A pure
/// function of the DB, plus `max_tokens` from the current definition.
///
/// # Errors
///
/// [`ContextError::NoPrefix`] when no `compaction_completed` sets `head`;
/// the other variants when the DB holds a bad prefix or a missing blob.
pub fn build(store: &Store, head: Seq, max_tokens: u32) -> Result<Request> {
    build_with(store, head, max_tokens, Vec::new())
}

/// [`build`] as if `next` were appended to the log after the tail: the
/// loop's request for a model step whose `inbox_delivered` commits with its
/// `step_started` (`agentd/loop.md`, `CallModel`). Once they commit,
/// [`build`] gives the same request.
///
/// # Errors
///
/// As [`build`].
pub fn build_with(
    store: &Store,
    head: Seq,
    max_tokens: u32,
    next: Vec<EventKind>,
) -> Result<Request> {
    let mut tail = store.tail(head)?;
    let after = tail.last().map_or(head, |e| e.seq);
    tail.extend(next.into_iter().zip(1..).map(|(kind, n)| Event {
        seq: Seq(after.get() + n),
        ts: crate::Timestamp(0),
        kind,
        source: crate::log::Source::agentd(),
        step_id: None,
    }));
    build_tail(store, head, &tail, max_tokens)
}

/// [`build`] over the events of `head`'s tail before `until`: the context
/// that a compaction fork reads (`core/compaction.md`, "Fork prompt"), with
/// `until` its `compaction_started`. The prefix is the one that set `head`.
///
/// # Errors
///
/// As [`build`].
pub fn build_before(store: &Store, head: Seq, until: Seq, max_tokens: u32) -> Result<Request> {
    let mut tail = store.tail(head)?;
    tail.retain(|e| e.seq < until);
    build_tail(store, head, &tail, max_tokens)
}

fn build_tail(store: &Store, head: Seq, tail: &[Event], max_tokens: u32) -> Result<Request> {
    let (seq, completed) = match find_start(store, tail, head)? {
        Start::Compacted { seq, completed } => (seq, completed),
        Start::Seeded { seq, seed } => {
            let bad = |e: crate::children::SeedError| ContextError::BadPrefix {
                seq,
                detail: e.to_string(),
            };
            let mut req = seed.request(max_tokens).map_err(bad)?;
            let mut rest = render_tail(store, tail)?.into_iter();
            // The role block is a user message: the first envelope joins it,
            // as consecutive user blocks merge.
            if let (Some(last), Some(first)) = (req.messages.last_mut(), rest.as_slice().first())
                && last.role == Role::User
                && first.role == Role::User
            {
                last.content.extend(first.content.iter().cloned());
                rest.next();
            }
            req.messages.extend(rest);
            return Ok(req);
        }
    };
    let prefix = completed.prefix;
    let bad = |detail: String| ContextError::BadPrefix { seq, detail };
    let tools = RawValue::from_string(prefix.tools).map_err(|e| bad(format!("tools: {e}")))?;
    let cache_ttl = [CacheTtl::FiveMinutes, CacheTtl::OneHour]
        .into_iter()
        .find(|t| t.as_str() == prefix.cache_ttl)
        .ok_or_else(|| bad(format!("cache_ttl {:?} is not 5m or 1h", prefix.cache_ttl)))?;
    let system = match prefix.system {
        // The context function's blocks, as stored (H5).
        Some(blocks) if (1..=3).contains(&blocks.len()) => System { blocks },
        Some(blocks) => return Err(bad(format!("system has {} blocks, not 1 to 3", blocks.len()))),
        None => {
            let state = state::text(store.db(), completed.state_version)?;
            System::new(prefix.identity, or(state, EMPTY_STATE), handoff(&completed.handoff))
        }
    };
    Ok(Request {
        model: prefix.model.0,
        max_tokens,
        thinking: prefix.thinking.unwrap_or(Json::Null),
        reasoning: prefix.reasoning,
        system,
        tools,
        messages: render_tail(store, tail)?,
        cache_ttl,
        upstream: None,
    })
}

fn or(text: String, empty: &str) -> String {
    if text.is_empty() { empty.to_owned() } else { text }
}

/// System block 3: the placeholder, or the stored handoff under its
/// "generated" label.
fn handoff(text: &str) -> String {
    if text.is_empty() {
        EMPTY_HANDOFF.to_owned()
    } else {
        format!("{GENERATED_HANDOFF}\n\n{text}")
    }
}

/// One rendered block and the role of its message.
enum Block {
    Assistant(Vec<Json>),
    ToolResult(Json),
    Envelope(Json),
}

impl Block {
    /// The message this block makes on its own: what [`merge`] gives a lone
    /// `tool_result` or envelope (a user message) and a lone assistant block.
    fn message(self) -> Message {
        match self {
            Self::Assistant(content) => Message { role: Role::Assistant, content },
            Self::ToolResult(b) | Self::Envelope(b) => {
                Message { role: Role::User, content: vec![b] }
            }
        }
    }
}

/// `render_tail(events)`: the tail rules. Renders `step_completed{Ok}` of a
/// model step, `step_completed` of a tool step and `inbox_delivered`; every
/// other event, and every fork step, renders nothing. Consecutive user
/// blocks merge into one message, `tool_result` blocks before envelopes.
///
/// `store` resolves blob outputs and a tool step that started before
/// `events`; each blob it holds is read once per render.
///
/// # Errors
///
/// [`ContextError::Blob`], [`ContextError::NoToolCall`], log failures.
pub fn render_tail(store: &Store, events: &[Event]) -> Result<Vec<Message>> {
    render(store, events.iter().filter(|e| !e.source.as_str().starts_with(FORK_SOURCE)))
}

/// The tail rules over `events` with no fork filter: the steps of one
/// compaction fork render as the tail renders the agent's own steps.
///
/// # Errors
///
/// As [`render_tail`].
pub fn render_fork(store: &Store, events: &[Event]) -> Result<Vec<Message>> {
    render(store, events.iter())
}

fn render<'e>(store: &Store, events: impl Iterator<Item = &'e Event>) -> Result<Vec<Message>> {
    let mut calls: HashMap<Seq, String> = HashMap::new();
    let mut blob_cache = Blobs::default();
    let mut blocks = Vec::new();
    for e in events {
        note_call(&mut calls, e);
        if let Some(b) = block(store, e, &calls, &mut blob_cache)? {
            blocks.push(b);
        }
    }
    Ok(merge(blocks))
}

/// [`render_tail`] event by event: what each event of `events` renders as a
/// tail of one event, with the tool calls of the whole slice read in one
/// pass. A tool completion whose step started in `events` costs no store
/// read, and every event renders the bytes of a one-event tail.
/// `crate::compaction::choose_head` sizes the events of a tail this way.
///
/// # Errors
///
/// As [`render_tail`].
pub(crate) fn render_each(store: &Store, events: &[Event]) -> Result<Vec<Vec<Message>>> {
    let own: Vec<&Event> =
        events.iter().filter(|e| !e.source.as_str().starts_with(FORK_SOURCE)).collect();
    let mut calls = HashMap::new();
    for e in &own {
        note_call(&mut calls, e);
    }
    let mut blob_cache = Blobs::default();
    let mut out: Vec<Vec<Message>> = Vec::with_capacity(own.len());
    for e in &own {
        let rendered = block(store, e, &calls, &mut blob_cache)?;
        out.push(rendered.map(Block::message).into_iter().collect());
    }
    Ok(out)
}

/// The blobs a render has read, so that a tail that names the same blob
/// more than once (the same file read twice, say) costs one `get_blob` per
/// blob, not per event. Bounded by the distinct hashes of the events
/// rendered.
#[derive(Default)]
struct Blobs {
    /// `None`: the DB has no such blob; kept so that every event that
    /// refers to it fails with its own seq.
    seen: HashMap<Hash, Option<Vec<u8>>>,
}

impl Blobs {
    /// The bytes of `hash`, read from `store` at most once per render.
    ///
    /// # Errors
    ///
    /// [`ContextError::Blob`] when the blob is missing; log failures.
    fn get(&mut self, store: &Store, hash: &Hash, seq: Seq) -> Result<Vec<u8>> {
        if let Some(got) = self.seen.get(hash) {
            return got.clone().ok_or_else(|| ContextError::Blob { hash: hash.clone(), seq });
        }
        let got = store.get_blob(hash)?;
        self.seen.insert(hash.clone(), got.clone());
        got.ok_or_else(|| ContextError::Blob { hash: hash.clone(), seq })
    }
}

/// Records the `tool_use_id` of a tool step's `step_started`, so that its
/// completion resolves with no store read.
fn note_call(calls: &mut HashMap<Seq, String>, e: &Event) {
    if let EventKind::StepStarted(s) = &e.kind
        && let (StepKind::Tool { call, .. }, Some(id)) = (&s.kind, e.step_id)
    {
        calls.insert(id, call.tool_use_id.clone());
    }
}

/// The block one event renders, if any: the tail rules for a single event.
fn block(
    store: &Store,
    e: &Event,
    calls: &HashMap<Seq, String>,
    blob_cache: &mut Blobs,
) -> Result<Option<Block>> {
    Ok(match &e.kind {
        EventKind::StepCompleted(c) => match &c.output {
            StepOutput::Model(r) if c.outcome == Outcome::Ok => {
                let content = match &r.content {
                    Json::Array(a) => a.clone(),
                    other => vec![other.clone()],
                };
                Some(Block::Assistant(content))
            }
            StepOutput::Tool(out) => {
                let id = tool_use_id(store, calls, e)?;
                Some(Block::ToolResult(tool_result(store, e.seq, &id, out, blob_cache)?))
            }
            StepOutput::Model(_) | StepOutput::Failed { .. } => None,
        },
        EventKind::InboxDelivered(d) => {
            Some(Block::Envelope(json!({"type": "text", "text": d.text})))
        }
        _ => None,
    })
}

/// Rule 1: consecutive user blocks form one message; within it, every
/// `tool_result` comes first, then the envelopes, each group in seq order.
fn merge(blocks: Vec<Block>) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::new();
    let mut results = Vec::new();
    let mut texts = Vec::new();
    let flush = |out: &mut Vec<Message>, results: &mut Vec<Json>, texts: &mut Vec<Json>| {
        if !results.is_empty() || !texts.is_empty() {
            let mut content = std::mem::take(results);
            content.append(texts);
            out.push(Message { role: Role::User, content });
        }
    };
    for block in blocks {
        match block {
            Block::Assistant(content) => {
                flush(&mut out, &mut results, &mut texts);
                out.push(Message { role: Role::Assistant, content });
            }
            Block::ToolResult(b) => results.push(b),
            Block::Envelope(b) => texts.push(b),
        }
    }
    flush(&mut out, &mut results, &mut texts);
    out
}

fn tool_use_id(store: &Store, calls: &HashMap<Seq, String>, e: &Event) -> Result<String> {
    let step_id = e.step_id.unwrap_or(e.seq);
    if let Some(id) = calls.get(&step_id) {
        return Ok(id.clone());
    }
    let started = store.read(step_id..=step_id)?.pop();
    match started.map(|s| s.kind) {
        Some(EventKind::StepStarted(s)) => match s.kind {
            StepKind::Tool { call, .. } => Ok(call.tool_use_id),
            StepKind::Model => Err(ContextError::NoToolCall { seq: e.seq, step_id }),
        },
        _ => Err(ContextError::NoToolCall { seq: e.seq, step_id }),
    }
}

fn tool_result(
    store: &Store,
    seq: Seq,
    id: &str,
    out: &ToolOutput,
    blob_cache: &mut Blobs,
) -> Result<Json> {
    let content = match &out.body {
        OutputBody::Text { text } => Json::String(text.clone()),
        OutputBody::Blob { blob, .. } => {
            let text = String::from_utf8(blob_cache.get(store, blob, seq)?)
                .map_err(|_| ContextError::Blob { hash: blob.clone(), seq })?;
            Json::String(text)
        }
        OutputBody::Image { text, image, media_type, .. } => {
            let bytes = blob_cache.get(store, image, seq)?;
            image_content(text, media_type, &bytes)
        }
    };
    Ok(json!({
        "type": "tool_result",
        "tool_use_id": id,
        "content": content,
        "is_error": out.is_error,
    }))
}

/// The `content` of a `tool_result` with an image (`core/provider.md`,
/// "Request body"): the text block, then the image block, its bytes as
/// standard base64.
fn image_content(text: &str, media_type: &str, bytes: &[u8]) -> Json {
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    json!([
        {"type": "text", "text": text},
        {"type": "image", "source": {"type": "base64", "media_type": media_type, "data": data}}
    ])
}
