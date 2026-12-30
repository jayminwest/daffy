//! The definition field -> primitive map and the "Definition fields"
//! table of each primitive page (`fleetd/dashboard.md`, "Definition
//! fields"). A row's primitive is the part of the loop the field changes.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value as Json;

use super::Primitive;
use crate::definition::{self, CHANNEL_FAMILIES, HookPoint};

use Primitive::{Context as C, Harness as H, Model as M, Tools as O, Trigger as T};

/// Every row of `agentd/definition.md`, "Fields", with its primitive and
/// its owner spec (that table's owner, as text), in the order of that
/// table. A new field is a row here in the same change.
const MAP: &[(&str, Primitive, &str)] = &[
    ("name", C, "core/context.md"),
    ("role", C, "core/context.md"),
    ("identity", C, "core/context.md"),
    ("model", M, "core/context.md"),
    ("thinking", M, "core/context.md"),
    ("reasoning", M, "core/context.md"),
    ("max_tokens", M, "core/context.md"),
    ("cache_ttl", M, "core/context.md"),
    ("timezone", C, "core/context.md"),
    ("context.js", C, "core/context.md"),
    ("context.timeout", C, "core/context.md"),
    ("version", H, "fleetd/definitions.md"),
    ("provider.base_url", M, "core/provider.md"),
    ("provider.upstream", M, "core/provider.md"),
    ("provider.session_id", M, "core/provider.md"),
    ("provider.connect_timeout", M, "core/provider.md"),
    ("provider.idle_timeout", M, "core/provider.md"),
    ("provider.total_timeout", M, "core/provider.md"),
    ("provider.bytes_per_token", M, "core/provider.md"),
    ("tools.enabled", O, "core/tools.md"),
    ("tools.workdir", O, "core/tools.md"),
    ("tools.bash.timeout", O, "core/tools.md"),
    ("tools.bash.max_timeout", O, "core/tools.md"),
    ("tools.background.max_runtime", O, "core/step.md (M3)"),
    ("tools.background.memory_max", O, "core/step.md (M3)"),
    ("tools.background.cpu_quota", O, "core/step.md (M3)"),
    ("tools.codemode.timeout", O, "core/codemode.md (M5)"),
    ("tools.codemode.memory_max", O, "core/codemode.md (M5)"),
    ("tools.codemode.max_calls", O, "core/codemode.md (M5)"),
    ("tools.codemode.parallel", O, "core/codemode.md (M5)"),
    ("channels.enabled", T, "core/channels.md"),
    ("channels.send_to", T, "core/channels.md"),
    ("channels.down_alert", T, "core/channels.md"),
    ("channels.ambient_wake", T, "core/inbox.md"),
    ("channels.<family>.allow_from", T, "core/inbox.md, adapter spec"),
    ("channels.<family>.*", T, "adapter spec"),
    ("channels.cli.max_text", T, "agentd/channels/cli.md"),
    ("channels.cli.follow_buffer", T, "agentd/channels/cli.md"),
    ("channels.web.max_text", T, "agentd/channels/web.md"),
    ("channels.web.allow_from", T, "agentd/channels/web.md"),
    ("operator.address", T, "core/channels.md"),
    ("operator.slack", T, "agentd/channels/slack.md"),
    ("hooks.<point>", H, "core/hooks.md"),
    ("hooks.timeout", H, "core/hooks.md"),
    ("hooks.idle_max_continues", H, "core/hooks.md"),
    ("hooks.path", H, "core/hooks.md"),
    ("plugins.memory_max", H, "core/harness.md"),
    ("state.path", C, "core/state.md"),
    ("files.require_view", C, "agentd/files.md"),
    ("files.git", C, "agentd/files.md"),
    ("files.max_hash_bytes", C, "agentd/files.md"),
    ("loop.max_parallel", H, "agentd/loop.md"),
    ("loop.stop_grace", H, "agentd/loop.md"),
    ("compaction.max_tokens", C, "core/compaction.md"),
    ("compaction.compact_at", C, "core/compaction.md"),
    ("compaction.keep_tokens", C, "core/compaction.md"),
    ("compaction.idle_min_tokens", C, "core/compaction.md"),
    ("compaction.max_steps", C, "core/compaction.md"),
    ("compaction.max_failures", C, "core/compaction.md"),
    ("compaction.models", C, "core/compaction.md"),
    ("compaction.prompt", C, "core/compaction.md"),
    ("limits.tool_output_lines", O, "core/log.md"),
    ("limits.tool_output_bytes", O, "core/log.md"),
    ("limits.blob_threshold", H, "core/log.md"),
    ("limits.disk_alert", H, "core/log.md"),
    ("limits.envelope_items", T, "core/inbox.md"),
    ("limits.envelope_bytes", T, "core/inbox.md"),
    ("limits.handoff_bytes", C, "core/compaction.md"),
    ("limits.state_bytes", C, "core/state.md"),
    ("limits.search_results", C, "core/state.md"),
    ("limits.poison", H, "core/step.md"),
    ("limits.fleetd_wait", H, "core/step.md"),
    ("limits.upstream_wait", M, "core/step.md"),
    ("limits.model_retries", M, "core/step.md"),
    ("limits.turn_steps", H, "agentd/loop.md"),
    ("limits.daily_cost", M, "fleetd/model-proxy.md (M3)"),
    ("limits.budget_resume", M, "fleetd/model-proxy.md (M3)"),
    ("definition.sync_wait", H, "fleetd/definitions.md (M3)"),
    ("definition.retry", H, "fleetd/definitions.md (M3)"),
    ("definition.check_every", H, "fleetd/definitions.md (M3)"),
    ("replication.heartbeat", H, "agentd/replication.md (M3)"),
    ("replication.batch_bytes", H, "agentd/replication.md (M3)"),
    ("replication.lag_alert", H, "agentd/replication.md (M3)"),
    ("children.max_subsessions", H, "core/children.md (M7)"),
    ("children.max_subagents", H, "core/children.md (M7)"),
    ("children.result_max", H, "core/children.md (M7)"),
    ("children.models", M, "core/children.md (M7)"),
    ("children.upstreams", M, "core/children.md (M7)"),
    ("children.worktree", H, "core/children.md (M7)"),
];

/// The primitive whose page shows `field`: a row of "Fields" (patterns
/// included, `hooks.<point>`), or a name a pattern row stands for
/// (`hooks.pre_step`, `channels.slack.allow_from`, `channels.slack.token`).
/// `None` for a name that is no field.
#[must_use]
pub fn primitive_of(field: &str) -> Option<Primitive> {
    let row = row_of(field)?;
    MAP.iter().find(|(f, ..)| *f == row).map(|(_, p, _)| *p)
}

/// The row of "Fields" that `field` is or that stands for it.
fn row_of(field: &str) -> Option<&'static str> {
    if let Some((f, ..)) = MAP.iter().find(|(f, ..)| *f == field) {
        return Some(f);
    }
    let family = |f: &str| f != "cli" && CHANNEL_FAMILIES.contains(&f);
    match field.split('.').collect::<Vec<_>>().as_slice() {
        ["hooks", point] if HookPoint::from_name(point).is_some() => Some("hooks.<point>"),
        ["channels", f, "allow_from"] if family(f) => Some("channels.<family>.allow_from"),
        ["channels", f, _, ..] if family(f) => Some("channels.<family>.*"),
        _ => None,
    }
}

/// One row of a "Definition fields" table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldRow {
    /// The dotted name; for a pattern row with no table, the pattern.
    pub field: String,
    /// The running value as TOML. `None`: not set, or a pattern row with
    /// no table (`(none)`).
    pub value: Option<String>,
    /// The definition leaves it out: the value is the default.
    pub default: bool,
    /// The latest saved version and its value, when that differs: saved,
    /// not yet loaded.
    pub latest: Option<(u64, Option<String>)>,
    /// The owner spec of its row of "Fields", its path only: `core/step.md`
    /// for `core/step.md (M3)`.
    pub owner: &'static str,
}

/// The spec path of an owner cell, without its milestone note.
fn spec_path(owner: &'static str) -> &'static str {
    owner.split_once(" (").map_or(owner, |(path, _)| path)
}

/// The "Definition fields" rows of `primitive`, in the order of "Fields":
/// each field's value in the definition text `running` (defaults filled
/// in), and its value in `latest` (`(version, text)`) where that differs.
/// A pattern row gives one row per table that either text has. A
/// `running` text that does not parse has no rows.
#[must_use]
pub fn fields(running: &str, latest: Option<(u64, &str)>, primitive: Primitive) -> Vec<FieldRow> {
    let Ok(def) = definition::parse(running) else { return Vec::new() };
    let written: toml::Table = running.parse().unwrap_or_default();
    let now = definition::leaves(&def);
    let saved = latest
        .and_then(|(n, text)| definition::parse(text).ok().map(|d| (n, definition::leaves(&d))));
    let mut out = Vec::new();
    for (row, _, owner) in MAP.iter().filter(|(_, p, _)| *p == primitive) {
        let owner = spec_path(owner);
        let names: BTreeSet<&str> = if row.contains('<') {
            let fits = |k: &&String| row_of(k) == Some(row);
            let mut names: BTreeSet<&str> = now.keys().filter(fits).map(String::as_str).collect();
            if let Some((_, s)) = &saved {
                names.extend(s.keys().filter(fits).map(String::as_str));
            }
            names
        } else {
            BTreeSet::from([*row])
        };
        if names.is_empty() {
            let field = (*row).to_owned();
            out.push(FieldRow { field, value: None, default: true, latest: None, owner });
        }
        for name in names {
            let value = toml_of(&now, name);
            let latest = saved.as_ref().and_then(|(n, s)| {
                let v = toml_of(s, name);
                (v != value).then_some((*n, v))
            });
            let default = !is_written(&written, name);
            out.push(FieldRow { field: name.to_owned(), value, default, latest, owner });
        }
    }
    out
}

/// The value of `name` in `leaves` as TOML; `None` when it has none.
fn toml_of(leaves: &BTreeMap<String, Json>, name: &str) -> Option<String> {
    let v = leaves.get(name).filter(|v| !v.is_null())?;
    toml::Value::try_from(v).ok().map(|v| v.to_string())
}

/// Whether the definition text's table sets `name`.
fn is_written(table: &toml::Table, name: &str) -> bool {
    let mut at = table;
    let segs: Vec<&str> = name.split('.').collect();
    for (i, seg) in segs.iter().enumerate() {
        match at.get(*seg) {
            Some(_) if i + 1 == segs.len() => return true,
            Some(toml::Value::Table(t)) => at = t,
            _ => return false,
        }
    }
    false
}

#[cfg(test)]
#[path = "fields_tests.rs"]
mod tests;
