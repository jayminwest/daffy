//! One `agent()` call's definition (`core/procedure.md`, "`agent(opts)`";
//! `core/harness.md`, "Profiles"): the options a script gives, and the
//! definition text built from them over a base agent's text, in the
//! procedure profile. Pure: fleetd builds it before it answers `Run`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::definition::{self, FieldError, Reasoning};

/// The tools the procedure profile lacks: removed from `tools.enabled`
/// and named in the call's `args.removed`, never an error.
pub const LACKING: [&str; 7] = [
    "set_timer",
    "cancel_timer",
    "send",
    "spawn_subagent",
    "spawn_subsession",
    "end_child",
    "list_children",
];

/// The definition tables `opts.harness` may set; each replaces the base's.
pub const HARNESS: [&str; 6] = ["loop", "limits", "compaction", "hooks", "plugins", "provider"];

/// The longest `label`.
pub const MAX_LABEL: usize = 80;

/// What `agent(opts)` gives: the call's `args` as the runner reports them.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opts {
    pub prompt: String,
    /// An agent's name: start from its latest saved definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How hard the model reasons (`core/context.md`). `None`: the base
    /// definition's level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Reasoning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<CallContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    /// Definition tables as JSON, each one of [`HARNESS`].
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub harness: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// `opts.context`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js: Option<String>,
}

impl Opts {
    /// The options of `agent(opts)` as the script gave them.
    ///
    /// # Errors
    ///
    /// Not an object of the known keys, no `prompt`, or a `label` over
    /// [`MAX_LABEL`] characters: the text of the `bad_args` answer.
    pub fn from_json(value: &Value) -> Result<Self, String> {
        let opts: Self = serde_json::from_value(value.clone()).map_err(|e| {
            format!(
                "agent(opts): {e}. Valid keys: prompt, definition, model, reasoning, context, \
                 tools, harness, label"
            )
        })?;
        if opts.label.as_ref().is_some_and(|l| l.chars().count() > MAX_LABEL) {
            return Err(format!("agent(opts): label is over {MAX_LABEL} characters"));
        }
        Ok(opts)
    }

    /// The call's name in the journal: its `label`, else `agent`.
    #[must_use]
    pub fn label(&self) -> &str {
        self.label.as_deref().unwrap_or("agent")
    }
}

/// The definition text of the call at `path` (`run-<id>/c<n>-<k>`, or
/// `run-<id>/e<epoch>-c<n>-<k>` from epoch 2) and
/// the tools the profile removed: `base` (the named agent's text, or
/// none) with `name` set to `path` and each option set over it, no
/// channels, then checked by `definition::parse` and the procedure
/// profile (a `cmd` hook is refused).
///
/// # Errors
///
/// Every [`FieldError`]: the call's `bad_args` answer.
pub fn call_definition(
    base: Option<&str>,
    opts: &Opts,
    path: &str,
) -> Result<(String, Vec<String>), Vec<FieldError>> {
    let mut table: toml::Table = match base {
        Some(text) => text.parse().map_err(|e| vec![FieldError::toml(text, &e)])?,
        None => toml::Table::new(),
    };
    let mut errors = Vec::new();
    table.insert("name".into(), path.into());
    if let Some(model) = &opts.model {
        table.insert("model".into(), model.as_str().into());
    }
    if let Some(reasoning) = &opts.reasoning {
        table.insert("reasoning".into(), reasoning.as_str().into());
    }
    if let Some(context) = &opts.context {
        if let Some(identity) = &context.identity {
            table.insert("identity".into(), identity.as_str().into());
        }
        if let Some(js) = &context.js {
            let mut c = section(&mut table, "context");
            c.insert("js".into(), js.as_str().into());
            table.insert("context".into(), c.into());
        }
    }
    for (key, value) in &opts.harness {
        if !HARNESS.contains(&key.as_str()) {
            let valid = Some(HARNESS.join(", "));
            errors.push(FieldError::new(
                &format!("harness.{key}"),
                None,
                "is not a table agent() sets",
                valid,
            ));
            continue;
        }
        match toml::Value::try_from(value) {
            Ok(v @ toml::Value::Table(_)) => {
                table.insert(key.clone(), v);
            }
            _ => errors.push(FieldError::new(
                &format!("harness.{key}"),
                None,
                "is not a table of definition fields",
                Some(format!("{{ ... }}, as the [{key}] table of a definition")),
            )),
        }
    }
    pinned(&mut table, opts, &mut errors);
    let mut tools = section(&mut table, "tools");
    let enabled: Vec<String> = match &opts.tools {
        Some(list) => list.clone(),
        None => tools
            .get("enabled")
            .and_then(toml::Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
            .unwrap_or_default(),
    };
    let (removed, kept): (Vec<String>, Vec<String>) =
        enabled.into_iter().partition(|t| LACKING.contains(&t.as_str()));
    tools.insert("enabled".into(), list(&kept));
    table.insert("tools".into(), tools.into());
    let mut channels = section(&mut table, "channels");
    channels.insert("enabled".into(), list(&[]));
    table.insert("channels".into(), channels.into());
    if !errors.is_empty() {
        return Err(errors);
    }
    let text = table.to_string();
    let cmd = cmd_hooks(&definition::parse(&text)?);
    if cmd.is_empty() { Ok((text, removed)) } else { Err(cmd) }
}

/// The procedure profile's refusal of each `cmd` hook of `def`.
fn cmd_hooks(def: &definition::Definition) -> Vec<FieldError> {
    def.hooks
        .points
        .iter()
        .flat_map(|(point, hooks)| hooks.iter().map(move |h| (point, h)))
        .filter(|(_, h)| !h.cmd.is_empty())
        .map(|(point, h)| {
            let field = format!("hooks.{} {:?}", point.as_str(), h.name);
            FieldError::new(
                &field,
                None,
                "a procedure call runs JS hooks only. Give js, not cmd",
                None,
            )
        })
        .collect()
}

/// The call's `model` and `provider.upstream` (`core/procedure.md`,
/// "Upstream"). A `model` over a base, with no `harness.provider`, runs
/// on the base's upstream for that model: its `children.upstreams` entry,
/// else `provider.upstream` (A25). A call with neither, as one with no
/// base and no `harness.provider.upstream`, is refused under the names
/// the script gives.
fn pinned(table: &mut toml::Table, opts: &Opts, errors: &mut Vec<FieldError>) {
    if let Some(model) = &opts.model
        && !opts.harness.contains_key("provider")
    {
        let entry = table
            .get("children")
            .and_then(|c| c.get("upstreams"))
            .and_then(|u| u.get(model.as_str()))
            .and_then(toml::Value::as_str)
            .map(str::to_owned);
        if let Some(upstream) = entry {
            let mut provider = section(table, "provider");
            provider.insert("upstream".into(), upstream.into());
            table.insert("provider".into(), provider.into());
        }
    }
    if !table.contains_key("model") {
        let valid = Some("agent({ model: \"<model>\", ... }), or a definition".to_owned());
        errors.push(FieldError::new("model", None, "is required with no definition", valid));
    }
    if table.get("provider").and_then(|p| p.get("upstream")).is_none() {
        errors.push(FieldError::new(
            "harness.provider.upstream",
            None,
            "is required: the call's definition pins no upstream",
            Some("harness: { provider: { upstream: \"anthropic\" } }".to_owned()),
        ));
    }
}

fn list(names: &[String]) -> toml::Value {
    toml::Value::Array(names.iter().cloned().map(Into::into).collect())
}

/// The table `name` of `table`, taken out of it (a new one when it has none).
fn section(table: &mut toml::Table, name: &str) -> toml::Table {
    match table.remove(name) {
        Some(toml::Value::Table(t)) => t,
        _ => toml::Table::new(),
    }
}

#[cfg(test)]
#[path = "call_tests.rs"]
mod tests;
