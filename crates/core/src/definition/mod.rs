//! The agent definition (`agentd/definition.md`): the schema of
//! `definition.toml`, its value formats, and [`FieldError`].
//!
//! [`parse`] checks every field name, type and unit, fills every default from
//! the owner spec's "Config" section, and returns every problem at once. It
//! is pure, so every binary gets the same [`Definition`] from one text.
//! Checks that need the binary or the disk (tools and channels that exist,
//! hook paths, `name` against the `agent` table) are the caller's
//! (`agentd/startup.md`, "Validation").
//!
//! Fields of a later milestone parse and validate from M0; their consumers
//! ignore them until their milestone.

mod build;
mod compaction;
mod error;
mod hooks;
mod read;
mod reasoning;
mod schema;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::Hash;
use crate::units::{self, Percent, Size, Usd};

pub use error::FieldError;
pub use hooks::{Hook, HookMatch, HookPoint};
pub use reasoning::Reasoning;
pub(crate) use schema::suggest;
pub use schema::{CHANNEL_FAMILIES, field_names};

/// A parsed, valid definition with every default filled in.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Definition {
    /// The agent's name, `[a-z0-9-]+`.
    pub name: String,
    /// One line on what the agent is for. Empty if not set.
    pub role: String,
    /// The identity text.
    pub identity: String,
    /// The model id.
    pub model: String,
    /// The provider's `thinking` object, sent as is. `None`: left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Json>,
    /// How hard the model reasons (`core/context.md`, "Config"). `None`: the
    /// provider's own default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Reasoning>,
    /// Output tokens per model call.
    pub max_tokens: u32,
    /// TTL of each cache breakpoint: 5 minutes or 1 hour.
    #[serde(with = "units::duration")]
    pub cache_ttl: Duration,
    /// IANA zone for every time that the model sees.
    pub timezone: String,
    /// fleetd's version number (M3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    /// `core/provider.md`.
    pub provider: Provider,
    /// `core/tools.md`, `core/step.md`.
    pub tools: Tools,
    /// `core/channels.md`, `core/inbox.md`, adapter specs.
    pub channels: Channels,
    /// `core/channels.md`.
    pub operator: Operator,
    /// `core/hooks.md`.
    pub hooks: Hooks,
    /// `core/harness.md`.
    pub plugins: Plugins,
    /// `core/state.md`.
    pub state: State,
    /// `agentd/files.md`.
    pub files: Files,
    /// `agentd/loop.md`.
    #[serde(rename = "loop")]
    pub loop_: Loop,
    /// `core/compaction.md`.
    pub compaction: Compaction,
    /// Limits of every owner.
    pub limits: Limits,
    /// `fleetd/definitions.md` (M3).
    pub definition: DefinitionSync,
    /// `agentd/replication.md` (M3).
    pub replication: Replication,
    /// `core/children.md` (M7).
    pub children: Children,
    /// `core/context.md`, "Context function".
    pub context: Context,
}

impl Definition {
    /// The models a fresh subsession or a subagent may use (`core/children.md`, A23).
    #[must_use]
    pub fn child_models(&self) -> &[String] {
        self.children.models.as_deref().unwrap_or(std::slice::from_ref(&self.model))
    }

    /// The `OpenRouter` upstream that `model` is pinned to (`core/children.md`,
    /// "Model"): `provider.upstream` for the agent's own model, else the
    /// model's `children.upstreams` entry, else `provider.upstream`.
    #[must_use]
    pub fn upstream_for(&self, model: &str) -> &str {
        if model == self.model {
            return &self.provider.upstream;
        }
        self.children.upstreams.get(model).map_or(&self.provider.upstream, String::as_str)
    }
}

/// `[provider]` (`core/provider.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Provider {
    pub base_url: String,
    pub upstream: String,
    /// Default `daffy-<name>`.
    pub session_id: String,
    #[serde(with = "units::duration")]
    pub connect_timeout: Duration,
    #[serde(with = "units::duration")]
    pub idle_timeout: Duration,
    #[serde(with = "units::duration")]
    pub total_timeout: Duration,
    pub bytes_per_token: u32,
}

/// `[tools]` (`core/tools.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tools {
    /// The tools that the model may call.
    pub enabled: Vec<String>,
    pub workdir: PathBuf,
    pub bash: Bash,
    pub background: Background,
    pub codemode: Codemode,
}

/// `[tools.bash]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Bash {
    #[serde(with = "units::duration")]
    pub timeout: Duration,
    #[serde(with = "units::duration")]
    pub max_timeout: Duration,
}

/// `[tools.background]` (`core/step.md`, M3). It deserializes too: agentd
/// hands it to its root helper in a job file (`agentd/vm.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Background {
    #[serde(with = "units::duration")]
    pub max_runtime: Duration,
    pub memory_max: Size,
    pub cpu_quota: Percent,
}

/// `[tools.codemode]` (`core/codemode.md`, M5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Codemode {
    #[serde(with = "units::duration")]
    pub timeout: Duration,
    pub memory_max: Size,
    pub max_calls: u32,
    pub parallel: u32,
}

/// `[channels]` (`core/channels.md`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Channels {
    /// Enabled channel families.
    pub enabled: Vec<String>,
    /// Addresses that `send` may reach in addition to `operator` and sources.
    pub send_to: Vec<String>,
    #[serde(with = "units::duration")]
    pub down_alert: Duration,
    /// Quiet time after the newest ambient item before the agent wakes
    /// (`core/inbox.md`, "Ambient items"). `None`: `off`.
    #[serde(serialize_with = "units::opt_duration")]
    pub ambient_wake: Option<Duration>,
    /// `[channels.cli]` (`agentd/channels/cli.md`).
    pub cli: CliChannel,
    /// `[channels.web]` (`agentd/channels/web.md`).
    pub web: WebChannel,
    /// `[channels.<family>]` of every other family that the file sets.
    #[serde(flatten)]
    pub families: BTreeMap<String, Family>,
}

impl Channels {
    /// The `allow_from` list that governs an item of the source family
    /// `source_family` (`core/inbox.md`): `channels.web.allow_from` for
    /// `chat` items and the `web` channel (`agentd/channels/web.md`,
    /// "Addresses"), else the family's table. `None`: no list, so every
    /// sender is allowed.
    #[must_use]
    pub fn allow_from(&self, source_family: &str) -> Option<&[String]> {
        if matches!(source_family, "chat" | "web") {
            return Some(&self.web.allow_from);
        }
        self.families.get(source_family)?.allow_from.as_deref()
    }
}

/// `[channels.web]` (`agentd/channels/web.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebChannel {
    /// The largest text, in bytes, that `send` accepts.
    pub max_text: Size,
    /// Senders that may reach the agent: `operator`, an agent's name, or
    /// `agents` for every fleet agent.
    pub allow_from: Vec<String>,
}

/// `[channels.<family>]` of a family other than `cli`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Family {
    /// Senders that may reach the agent (`core/inbox.md`). `None`: not set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_from: Option<Vec<String>>,
    /// The other keys, as written. The adapter spec owns them (later milestones).
    #[serde(flatten)]
    pub settings: BTreeMap<String, Json>,
}

/// `[channels.cli]` (`agentd/channels/cli.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CliChannel {
    pub max_text: Size,
    pub follow_buffer: u32,
}

/// `[operator]` (`core/channels.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Operator {
    /// Where `operator` resolves. `None`: not set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// The operator's Slack user id (`agentd/channels/slack.md`). `None`: not set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slack: Option<String>,
}

/// `[hooks]` (`core/hooks.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hooks {
    /// The hooks of each point, in definition order. A point with no hooks has no entry.
    #[serde(flatten)]
    pub points: BTreeMap<HookPoint, Vec<Hook>>,
    #[serde(with = "units::duration")]
    pub timeout: Duration,
    pub idle_max_continues: u32,
    pub path: String,
}

/// `[context]` (`core/context.md`, "Context function").
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Context {
    /// The source of the context function. `None`: the default blocks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub js: Option<String>,
    #[serde(with = "units::duration")]
    pub timeout: Duration,
}

/// `[plugins]` (`core/harness.md`): the JS plug-ins' sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Plugins {
    /// The runtime memory limit of one plug-in run.
    pub memory_max: Size,
}

/// `[state]` (`core/state.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct State {
    pub path: PathBuf,
}

/// `[files]` (`agentd/files.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Files {
    pub require_view: RequireView,
    pub git: bool,
    pub max_hash_bytes: Size,
}

/// `files.require_view` (`agentd/files.md`, "guard"): which refusals a
/// `write` or an `edit` of an existing file gets. `true` is `Always` and
/// `false` is `Off`; the three names are the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RequireView {
    /// Refuse a file that changed since the model last read it, and one
    /// that the model never read in this context.
    Always,
    /// Refuse only a file that changed since the model last read it. A
    /// file the model never read is the model's to write.
    Stale,
    /// Refuse neither: `write` and `edit` run whatever the model last saw.
    Off,
}

/// `[loop]` (`agentd/loop.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Loop {
    pub max_parallel: u32,
    #[serde(with = "units::duration")]
    pub stop_grace: Duration,
}

/// `[definition]` (`fleetd/definitions.md`, M3): the sync task in agentd.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DefinitionSync {
    #[serde(with = "units::duration")]
    pub sync_wait: Duration,
    #[serde(with = "units::duration")]
    pub retry: Duration,
    #[serde(with = "units::duration")]
    pub check_every: Duration,
}

/// `[replication]` (`agentd/replication.md`, M3): the push to fleetd.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Replication {
    #[serde(with = "units::duration")]
    pub heartbeat: Duration,
    pub batch_bytes: Size,
    #[serde(with = "units::duration")]
    pub lag_alert: Duration,
}

/// `[children]` (`core/children.md`, M7): caps and defaults for children.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Children {
    pub max_subsessions: u32,
    pub max_subagents: u32,
    /// Tokens of a result item's body and of a subagent's `send` to `parent`.
    pub result_max: u64,
    /// The models a fresh subsession or a subagent may use. `None`: only
    /// `model` (`Definition::child_models`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
    /// The upstream of each child model that `provider.upstream` does not
    /// serve (`Definition::upstream_for`).
    pub upstreams: BTreeMap<String, String>,
    pub worktree: bool,
}

/// `[compaction]` (`core/compaction.md`).
///
/// The three thresholds are the ones the definition's own `model` runs with:
/// scaled under its `compaction.models` window, if the file declares one
/// ([`Compaction::thresholds_for`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Compaction {
    pub max_tokens: u64,
    pub compact_at: u64,
    pub keep_tokens: u64,
    pub idle_min_tokens: u64,
    pub max_steps: u32,
    pub max_failures: u32,
    /// The context window of a model, in tokens, by model id
    /// (`compaction.models`): the three thresholds above scale under it.
    pub models: BTreeMap<String, u64>,
    /// The fork's instruction message. `None`: the built-in text (`core/compaction.md`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

impl Compaction {
    /// The thresholds `model` runs with: the definition's own, scaled under
    /// the model's context window when `compaction.models` has one
    /// (`core/compaction.md`, "Model windows").
    #[must_use]
    pub fn thresholds_for(&self, model: &str) -> Thresholds {
        let own = Thresholds {
            max_tokens: self.max_tokens,
            compact_at: self.compact_at,
            keep_tokens: self.keep_tokens,
        };
        self.models.get(model).map_or(own, |&window| own.under(window))
    }
}

/// The three compaction thresholds of one model ([`Compaction::thresholds_for`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    pub max_tokens: u64,
    pub compact_at: u64,
    pub keep_tokens: u64,
}

impl Thresholds {
    /// These thresholds under a context window of `window` tokens. The
    /// ratios are the defaults themselves for a 1M window: `max_tokens` is
    /// 3/10 of the window, `compact_at` 89% of `max_tokens` and
    /// `keep_tokens` a 15th of it (300000, 267000, 20000). A smaller window
    /// scales all three down; a value that is already smaller is kept.
    #[must_use]
    pub fn under(self, window: u64) -> Self {
        let max_tokens = self.max_tokens.min(window * 3 / 10);
        let compact_at = self.compact_at.min(max_tokens * 89 / 100);
        let keep_tokens = self.keep_tokens.min(max_tokens / 15);
        Self { max_tokens, compact_at, keep_tokens }
    }
}

/// `[limits]`. Each field's owner is in `agentd/definition.md`, "Fields".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Limits {
    pub tool_output_lines: u32,
    pub tool_output_bytes: Size,
    pub blob_threshold: Size,
    pub disk_alert: Percent,
    pub envelope_items: u32,
    pub envelope_bytes: Size,
    pub handoff_bytes: Size,
    pub state_bytes: Size,
    pub search_results: u32,
    pub poison: u32,
    #[serde(with = "units::duration")]
    pub fleetd_wait: Duration,
    /// Upstream down time before `upstream_down` (O26, PROPOSED).
    #[serde(with = "units::duration")]
    pub upstream_wait: Duration,
    pub model_retries: u32,
    /// Steps in one turn before a pause. `None`: no limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_steps: Option<u32>,
    /// `fleetd/model-proxy.md` (M3). `None`: no budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_cost: Option<Usd>,
    /// `operator` or `auto` (`fleetd/model-proxy.md`, "Budgets", M3).
    pub budget_resume: String,
}

/// Parses a definition: TOML, then every field name, type and unit.
///
/// # Errors
///
/// Every [`FieldError`] found: unknown names first, then types and units. [`error::render`] prints them.
pub fn parse(text: &str) -> Result<Definition, Vec<FieldError>> {
    let table: toml::Table = text.parse().map_err(|e| vec![FieldError::toml(text, &e)])?;
    let mut errors = schema::check_names(&table);
    let def = build::build(&table, &mut errors);
    if errors.is_empty() { Ok(def) } else { Err(errors) }
}

/// The definition version of `text` (`README.md`, glossary):
/// `sha256:<first 12 hex of its sha256>`, and `v<n> (sha256:…)` when the
/// text has fleetd's `version = <n>` (M3).
#[must_use]
pub fn version(text: &str) -> String {
    let hash = Hash::of(text.as_bytes());
    let short = format!("sha256:{}", &hash.hex()[..12]);
    match number(text) {
        Some(n) => format!("v{n} ({short})"),
        None => short,
    }
}

/// fleetd's version number in `text`: its top-level integer `version`, if
/// the text is TOML and has one that is not negative.
#[must_use]
pub fn number(text: &str) -> Option<u64> {
    let table: toml::Table = text.parse().ok()?;
    table.get("version")?.as_integer().and_then(|n| u64::try_from(n).ok())
}

/// The dotted names of the fields whose values differ, sorted. Defaults
/// count as values, so writing a default out is no change.
#[must_use]
pub fn diff(old: &Definition, new: &Definition) -> Vec<String> {
    let (old, new) = (schema::leaves(old), schema::leaves(new));
    let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    names.into_iter().filter(|n| old.get(*n) != new.get(*n)).cloned().collect()
}

/// Every field of `def` by dotted name, with its value as JSON (defaults
/// filled in): one entry per field, per channel family key and per hook
/// point that `def` has. A field that is not set (`None`) has no entry.
#[must_use]
pub fn leaves(def: &Definition) -> BTreeMap<String, Json> {
    schema::leaves(def)
}

pub use error::render;

#[cfg(test)]
mod spec_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod windows_tests;
