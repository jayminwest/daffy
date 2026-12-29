//! The seed of a subsession (`core/children.md`, "Subsession", "Seed"):
//! the request prefix it starts from, stored as the blob that
//! `subsession_seeded` names.

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value as Json, json};

use super::ChildContext;
use crate::context::{self, ContextError, ContextFn, EMPTY_HANDOFF, EMPTY_STATE, Parts, Render};
use crate::definition::{Definition, Reasoning};
use crate::log::payloads::{AlertRaised, ModelId, Prefix, StepKind};
use crate::log::{EventKind, LogError, Store};
use crate::plugin::PluginRun;
use crate::provider::{CacheTtl, Message, Request, Role, System};
use crate::{Seq, compaction};

/// One spawn of a subsession, as its start step has it.
#[derive(Debug, Clone, Copy)]
pub struct Spawn<'a> {
    /// The parent's path (`ChildPath`), as the role block names it.
    pub parent: &'a str,
    /// The spawn step: the subsession's id.
    pub step_id: Seq,
    pub task: &'a str,
    pub context: ChildContext,
    /// The model of a `fresh` subsession ([`model_for`](super::model_for));
    /// a fork has the parent's.
    pub model: &'a str,
    /// The reasoning level of a `fresh` subsession
    /// ([`reasoning_for`](super::reasoning_for)); a fork has the parent's.
    pub reasoning: Option<Reasoning>,
}

/// The request prefix a subsession starts from: its first request is
/// [`Seed::request`]. Stored as the blob of `subsession_seeded.prefix`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Seed {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Json>,
    /// How hard the model reasons (`core/context.md`). `None`: no level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Reasoning>,
    /// `5m` or `1h`.
    pub cache_ttl: String,
    /// The three system blocks, as sent.
    pub identity: String,
    pub state: String,
    pub handoff: String,
    /// The tools array, canonical JSON: the parent's, byte for byte (invariant 2).
    pub tools: String,
    /// The messages, the role block last.
    pub messages: Vec<Message>,
    /// The context function's system blocks, sent in place of the three
    /// above: a fresh seed's own, or a fork's parent's (`core/context.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<Vec<String>>,
    /// The context function's run for a fresh seed (`core/harness.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<PluginRun>,
}

/// A seed that cannot be made or read.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SeedError {
    /// The step is not a tool step of a model step that completed.
    #[error("step {step_id} is not a spawn step: {problem}")]
    NotASpawn { step_id: Seq, problem: String },
    /// The blob is not a seed this binary reads.
    #[error("the seed blob does not decode: {detail}. Restore the DB from the fleetd replica")]
    Blob { detail: String },
    #[error(transparent)]
    Context(#[from] ContextError),
}

impl SeedError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotASpawn { .. } => "not_found",
            Self::Blob { .. } => "db_corrupt",
            Self::Context(e) => e.code(),
        }
    }
}

impl From<LogError> for SeedError {
    fn from(e: LogError) -> Self {
        Self::Context(e.into())
    }
}

/// The role block (A8, A22): the last message of every seed.
#[must_use]
pub fn role_block(spawn: &Spawn<'_>, result_max: u64) -> String {
    let (id, parent) = (spawn.step_id, spawn.parent);
    format!(
        "You are subsession {id} of {parent}. Your only task: {task}. You are not {parent}. \
         End your turn when the task is done: your last message is your result. Your parent \
         reads at most {result_max} tokens of it: put details in files and name them.",
        task = spawn.task,
    )
}

fn user(text: &str) -> Message {
    Message { role: Role::User, content: vec![json!({"type": "text", "text": text})] }
}

/// The seed of `spawn` in the parent's `store`, with the parent's `def`:
///
/// - `fork`: the parent's last request, the request of the model step that
///   called the spawn (the same bytes as `compaction::fork_request` takes
///   from the log, so the warm cache serves it), then the role block.
/// - `fresh`: the parent's tools array at its head, an identity rendered
///   from the parent's definition (`compaction::identity`), empty state and
///   handoff, then the role block. With `function` (the parent's
///   `context.js`), its blocks, rendered with reason `Seed`; on its
///   failure, the default blocks and the `context_plugin_failed` alert
///   (H9), which the caller raises in the parent's log.
///
/// # Errors
///
/// [`SeedError::NotASpawn`] when `spawn.step_id` is not a tool step of a
/// completed model step; the head's prefix errors of `context::build`.
pub fn seed(
    store: &Store,
    def: &Definition,
    spawn: &Spawn<'_>,
    function: Option<&ContextFn>,
) -> Result<(Seed, Option<AlertRaised>), SeedError> {
    let head = store.head()?;
    let role = user(&role_block(spawn, def.children.result_max));
    match spawn.context {
        ChildContext::Fork => {
            let until = model_completed(store, spawn.step_id)?;
            let mut req = context::build_before(store, head, until, def.max_tokens)?;
            req.messages.push(role);
            let functional = context::start_at(store, head)?.prefix().system.is_some();
            let seed = Seed {
                model: req.model,
                thinking: Some(req.thinking).filter(|t| !t.is_null()),
                reasoning: req.reasoning,
                cache_ttl: req.cache_ttl.as_str().to_owned(),
                identity: req.system.identity().to_owned(),
                state: req.system.state().to_owned(),
                handoff: req.system.handoff().to_owned(),
                tools: req.tools.get().to_owned(),
                messages: req.messages,
                system: functional.then_some(req.system.blocks),
                plugin: None,
            };
            Ok((seed, None))
        }
        ChildContext::Fresh => {
            let (_, at) =
                context::completed_at(store, head)?.ok_or(ContextError::NoPrefix { head })?;
            let ttl = CacheTtl::from_duration(def.cache_ttl).unwrap_or_default();
            let mut seed = Seed {
                model: spawn.model.to_owned(),
                thinking: def.thinking.clone(),
                reasoning: spawn.reasoning,
                cache_ttl: ttl.as_str().to_owned(),
                identity: compaction::identity(def, None),
                state: EMPTY_STATE.to_owned(),
                handoff: EMPTY_HANDOFF.to_owned(),
                tools: at.prefix.tools,
                messages: vec![role],
                system: None,
                plugin: None,
            };
            let mut alert = None;
            if let Some(f) = function {
                let render = Render { prefix: seed.prefix(), function: Some(f.clone()) };
                let parts = Parts { reason: "Seed", now: store.now(), state: None, handoff: "" };
                let (prefix, failed) = render.render(&parts);
                (seed.system, seed.plugin) = (prefix.system, prefix.plugin);
                alert = failed.map(|f| f.seed_alert(spawn.step_id));
            }
            Ok((seed, alert))
        }
    }
}

/// The `step_completed` of the model step that called tool step `step_id`.
fn model_completed(store: &Store, step_id: Seq) -> Result<Seq, SeedError> {
    let not = |problem: &str| SeedError::NotASpawn { step_id, problem: problem.to_owned() };
    let started = store.read(step_id..=step_id)?.pop().map(|e| e.kind);
    let Some(EventKind::StepStarted(s)) = started else {
        return Err(not("it has no step_started"));
    };
    let StepKind::Tool { call, .. } = s.kind else { return Err(not("it is a model step")) };
    let model = i64::try_from(call.model_step.get()).unwrap_or(i64::MAX);
    let seq: Option<i64> = store
        .db()
        .query_row(
            "SELECT seq FROM events WHERE kind = 'step_completed' AND step_id = ?1",
            [model],
            |r| r.get(0),
        )
        .optional()
        .map_err(LogError::from)?;
    let seq = seq.ok_or_else(|| not("its model step has no step_completed"))?;
    Ok(Seq(u64::try_from(seq).unwrap_or(0)))
}

impl Seed {
    /// The prefix this seed sends. It has no definition version: the
    /// subsession's parent rendered it.
    #[must_use]
    pub fn prefix(&self) -> Prefix {
        Prefix {
            definition: String::new(),
            model: ModelId(self.model.clone()),
            upstream: None,
            thinking: self.thinking.clone(),
            reasoning: self.reasoning,
            cache_ttl: self.cache_ttl.clone(),
            identity: self.identity.clone(),
            tools: self.tools.clone(),
            system: self.system.clone(),
            plugin: self.plugin.clone(),
        }
    }

    /// The blob bytes.
    #[must_use]
    pub fn blob(&self) -> Vec<u8> {
        // A Seed holds only strings and JSON values: it always encodes.
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// The seed in `bytes`.
    ///
    /// # Errors
    ///
    /// [`SeedError::Blob`] when the bytes are not a seed.
    pub fn from_blob(bytes: &[u8]) -> Result<Self, SeedError> {
        serde_json::from_slice(bytes).map_err(|e| SeedError::Blob { detail: e.to_string() })
    }

    /// The subsession's first request: the seed as it is, with
    /// `max_tokens` from its definition.
    ///
    /// # Errors
    ///
    /// [`SeedError::Blob`] when the tools array is not JSON or the TTL is
    /// not `5m` or `1h`.
    pub fn request(&self, max_tokens: u32) -> Result<Request, SeedError> {
        let bad = |detail: String| SeedError::Blob { detail };
        let tools = RawValue::from_string(self.tools.clone()).map_err(|e| bad(e.to_string()))?;
        let cache_ttl = [CacheTtl::FiveMinutes, CacheTtl::OneHour]
            .into_iter()
            .find(|t| t.as_str() == self.cache_ttl)
            .ok_or_else(|| bad(format!("cache_ttl {:?} is not 5m or 1h", self.cache_ttl)))?;
        Ok(Request {
            model: self.model.clone(),
            max_tokens,
            thinking: self.thinking.clone().unwrap_or(Json::Null),
            reasoning: self.reasoning,
            system: match &self.system {
                Some(blocks) => System { blocks: blocks.clone() },
                None => {
                    System::new(self.identity.clone(), self.state.clone(), self.handoff.clone())
                }
            },
            tools,
            messages: self.messages.clone(),
            cache_ttl,
            upstream: None,
        })
    }
}
