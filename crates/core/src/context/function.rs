//! The context function (`core/context.md`, "Context function"; H8, H9): a
//! plug-in that renders the `system` blocks of a prefix. It runs only where
//! a prefix is rendered ([`Render::render`]: a compaction, a fresh
//! subsession's seed), and its blocks are stored with the prefix, so a
//! stored prefix is never rendered again (H5).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value as Json, json};

use crate::definition::Definition;
use crate::log::payloads::{AlertRaised, Prefix};
use crate::plugin::{ErrorKind, PluginError, PluginRun, Runtime};
use crate::{Seq, Timestamp};

use super::{EMPTY_STATE, handoff, or};

/// The most system blocks a context function may give.
const MAX_BLOCKS: usize = 3;

/// The context function of one definition version, ready to run.
#[derive(Clone)]
pub struct ContextFn {
    source: String,
    timeout: Duration,
    memory_max: u64,
    agent: String,
    /// The input's `definition`: `name`, `role`, `identity`, `timezone`.
    definition: Json,
    runtime: Arc<dyn Runtime>,
}

impl fmt::Debug for ContextFn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextFn").field("agent", &self.agent).finish_non_exhaustive()
    }
}

impl ContextFn {
    /// The function of `def` (`context.js`), run in `runtime`; `None`
    /// when `def` sets none.
    #[must_use]
    pub fn of(def: &Definition, runtime: Arc<dyn Runtime>) -> Option<Self> {
        let source = def.context.js.clone()?;
        Some(Self {
            source,
            timeout: def.context.timeout,
            memory_max: def.plugins.memory_max.bytes(),
            agent: def.name.clone(),
            definition: json!({
                "name": def.name,
                "role": def.role,
                "identity": def.identity,
                "timezone": def.timezone,
            }),
            runtime,
        })
    }

    /// The blocks for a prefix with the fields of `prefix` and `parts`,
    /// or the error: the runtime's [`PluginError`], or `bad_output` for
    /// output that is not `{ "system": [...] }` with 1 to 3 texts that are
    /// not empty. Always the run.
    pub fn run(
        &self,
        prefix: &Prefix,
        parts: &Parts<'_>,
    ) -> (Result<Vec<String>, PluginError>, PluginRun) {
        let input = self.input(prefix, parts);
        let ran = self.runtime.run(&self.source, &input, self.timeout, self.memory_max);
        let blocks = ran
            .output
            .and_then(|out| blocks(out).map_err(|t| PluginError::new(ErrorKind::BadOutput, t)));
        (blocks, ran.run)
    }

    /// The input of `core/context.md`, "Context function".
    fn input(&self, prefix: &Prefix, parts: &Parts<'_>) -> Json {
        let tools: Vec<String> = serde_json::from_str::<Vec<Json>>(&prefix.tools)
            .unwrap_or_default()
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_owned))
            .collect();
        json!({
            "v": 1,
            "point": "context",
            "agent": self.agent,
            "now": crate::log::utc(parts.now),
            "reason": parts.reason,
            "model": prefix.model.0,
            "definition": self.definition,
            "tools": tools,
            "identity": prefix.identity,
            "state": parts.state,
            "handoff": parts.handoff,
            "default": default_blocks(&prefix.identity, parts.state, parts.handoff),
        })
    }
}

/// The function's output as blocks: `{ "system": [...] }`, 1 to 3 texts
/// that are not empty, and nothing else.
fn blocks(out: Json) -> Result<Vec<String>, String> {
    const FORM: &str = "Return { system: [\"...\"] } with 1 to 3 texts";
    let Json::Object(mut o) = out else {
        return Err(format!("the output is not an object. {FORM}."));
    };
    let Some(Json::Array(items)) = o.remove("system") else {
        return Err(format!("the output has no system array. {FORM}."));
    };
    if let Some(key) = o.keys().next() {
        return Err(format!("the output has the key {key:?}. {FORM}, and no other key."));
    }
    if items.is_empty() || items.len() > MAX_BLOCKS {
        return Err(format!("system has {} blocks. {FORM}.", items.len()));
    }
    items
        .into_iter()
        .enumerate()
        .map(|(i, b)| match b {
            Json::String(s) if !s.is_empty() => Ok(s),
            _ => Err(format!("system block {} is empty or not a text. {FORM}.", i + 1)),
        })
        .collect()
}

/// What a prefix is rendered from, besides the prefix itself.
#[derive(Debug, Clone, Copy)]
pub struct Parts<'a> {
    /// The `CompactionReason` as the input names it (`Threshold`), or
    /// `Seed` for a fresh subsession.
    pub reason: &'a str,
    pub now: Timestamp,
    /// The `state.md` text; `None` where there is no `state.md`.
    pub state: Option<&'a str>,
    /// The raw handoff, with no label.
    pub handoff: &'a str,
}

/// The three blocks that daffy sends with no function: the identity, the
/// state snapshot and the labelled handoff, placeholders included.
#[must_use]
pub fn default_blocks(identity: &str, state: Option<&str>, handoff_text: &str) -> Vec<String> {
    let state = or(state.unwrap_or_default().to_owned(), EMPTY_STATE);
    vec![identity.to_owned(), state, handoff(handoff_text)]
}

/// A prefix to store and the context function that renders its blocks:
/// what a compaction or a fresh seed is given. A plain [`Prefix`] is a
/// render with no function.
#[derive(Debug, Clone)]
pub struct Render {
    pub prefix: Prefix,
    pub function: Option<ContextFn>,
}

impl From<Prefix> for Render {
    fn from(prefix: Prefix) -> Self {
        Self { prefix, function: None }
    }
}

/// A context function that failed: the prefix has the default blocks.
#[derive(Debug, Clone)]
pub struct Failed {
    pub error: PluginError,
    agent: String,
}

impl Failed {
    /// `context_plugin_failed` for the compaction that `started` began.
    #[must_use]
    pub fn alert(&self, started: Seq) -> AlertRaised {
        AlertRaised::context_plugin_failed(started, &self.error.to_string(), &self.agent)
    }

    /// `context_plugin_failed` for the seed of the fresh subsession of
    /// spawn step `step_id`.
    #[must_use]
    pub fn seed_alert(&self, step_id: Seq) -> AlertRaised {
        AlertRaised::context_plugin_failed_seed(step_id, &self.error.to_string())
    }
}

impl Render {
    /// `render_prefix`: the prefix to store. With a function, its blocks
    /// and its run; on any error, the default blocks (`system` not set),
    /// the run, and the failure (H9).
    #[must_use]
    pub fn render(&self, parts: &Parts<'_>) -> (Prefix, Option<Failed>) {
        let mut prefix = self.prefix.clone();
        let Some(f) = &self.function else { return (prefix, None) };
        let (blocks, run) = f.run(&prefix, parts);
        prefix.plugin = Some(run);
        match blocks {
            Ok(blocks) => {
                prefix.system = Some(blocks);
                (prefix, None)
            }
            Err(error) => {
                prefix.system = None;
                (prefix, Some(Failed { error, agent: f.agent.clone() }))
            }
        }
    }
}
