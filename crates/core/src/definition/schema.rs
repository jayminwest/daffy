//! Field names: the index of `agentd/definition.md`, "Fields", the check
//! that every name in a file is known, and close-name suggestions.

use std::collections::BTreeMap;

use serde_json::Value as Json;

use super::hooks::HookPoint;
use super::{Definition, FieldError};

/// Every row of `agentd/definition.md`, "Fields", in its order. `<family>`
/// and `<point>` stand for a channel family and a hook point.
const FIELDS: &[&str] = &[
    "name",
    "role",
    "identity",
    "model",
    "thinking",
    "reasoning",
    "max_tokens",
    "cache_ttl",
    "timezone",
    "context.js",
    "context.timeout",
    "version",
    "provider.base_url",
    "provider.upstream",
    "provider.session_id",
    "provider.connect_timeout",
    "provider.idle_timeout",
    "provider.total_timeout",
    "provider.bytes_per_token",
    "tools.enabled",
    "tools.workdir",
    "tools.bash.timeout",
    "tools.bash.max_timeout",
    "tools.background.max_runtime",
    "tools.background.memory_max",
    "tools.background.cpu_quota",
    "tools.codemode.timeout",
    "tools.codemode.memory_max",
    "tools.codemode.max_calls",
    "tools.codemode.parallel",
    "channels.enabled",
    "channels.send_to",
    "channels.down_alert",
    "channels.ambient_wake",
    "channels.<family>.allow_from",
    "channels.<family>.*",
    "channels.cli.max_text",
    "channels.cli.follow_buffer",
    "channels.web.max_text",
    "channels.web.allow_from",
    "operator.address",
    "operator.slack",
    "hooks.<point>",
    "hooks.timeout",
    "hooks.idle_max_continues",
    "hooks.path",
    "plugins.memory_max",
    "state.path",
    "files.require_view",
    "files.git",
    "files.max_hash_bytes",
    "loop.max_parallel",
    "loop.stop_grace",
    "compaction.max_tokens",
    "compaction.compact_at",
    "compaction.keep_tokens",
    "compaction.idle_min_tokens",
    "compaction.max_steps",
    "compaction.max_failures",
    "compaction.models",
    "compaction.prompt",
    "limits.tool_output_lines",
    "limits.tool_output_bytes",
    "limits.blob_threshold",
    "limits.disk_alert",
    "limits.envelope_items",
    "limits.envelope_bytes",
    "limits.handoff_bytes",
    "limits.state_bytes",
    "limits.search_results",
    "limits.poison",
    "limits.fleetd_wait",
    "limits.upstream_wait",
    "limits.model_retries",
    "limits.turn_steps",
    "limits.daily_cost",
    "limits.budget_resume",
    "definition.sync_wait",
    "definition.retry",
    "definition.check_every",
    "replication.heartbeat",
    "replication.batch_bytes",
    "replication.lag_alert",
    "children.max_subsessions",
    "children.max_subagents",
    "children.result_max",
    "children.models",
    "children.upstreams",
    "children.worktree",
];

/// The channel families a definition can configure (README glossary,
/// "channel"). `cli` and `web` have their own fields; the others belong to
/// specs of later milestones and keep their keys as written.
pub const CHANNEL_FAMILIES: [&str; 5] = ["agent", "cli", "dashboard", "slack", "web"];

/// Every field name of `agentd/definition.md`, "Fields", patterns included.
#[must_use]
pub fn field_names() -> &'static [&'static str] {
    FIELDS
}

/// What a dotted name is in the schema.
#[derive(Debug, PartialEq, Eq)]
enum Lookup {
    /// A field with a value.
    Leaf,
    /// A table that holds fields.
    Table,
    /// An adapter table: any key below is valid.
    Open,
    /// Not a field. The text, if any, says why it is not one.
    Unknown(Option<&'static str>),
}

fn literal(f: &str) -> bool {
    !f.contains('<')
}

fn lookup(segs: &[&str]) -> Lookup {
    let path = segs.join(".");
    if FIELDS.iter().any(|f| literal(f) && *f == path) {
        return Lookup::Leaf;
    }
    let below = format!("{path}.");
    if FIELDS.iter().any(|f| literal(f) && f.starts_with(&below)) {
        return Lookup::Table;
    }
    match segs {
        ["channels", fam] if CHANNEL_FAMILIES.contains(fam) => Lookup::Table,
        ["channels", "cli", "allow_from"] => Lookup::Unknown(Some(
            "allow_from does not apply to cli: the socket checks the uid (agentd/channels/cli.md)",
        )),
        ["channels", fam, "allow_from"] if CHANNEL_FAMILIES.contains(fam) => Lookup::Leaf,
        ["channels", fam, _, ..] if *fam != "cli" && CHANNEL_FAMILIES.contains(fam) => Lookup::Open,
        ["hooks", point] if HookPoint::from_name(point).is_some() => Lookup::Leaf,
        _ => Lookup::Unknown(None),
    }
}

/// Every concrete name a suggestion can give: fields, tables, expanded patterns.
fn candidates() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for f in FIELDS.iter().filter(|f| literal(f)) {
        let segs: Vec<&str> = f.split('.').collect();
        for i in 1..segs.len() {
            out.push(segs[..i].join("."));
        }
        out.push((*f).to_owned());
    }
    for fam in CHANNEL_FAMILIES {
        out.push(format!("channels.{fam}"));
        if fam != "cli" {
            out.push(format!("channels.{fam}.allow_from"));
        }
    }
    out.extend(HookPoint::ALL.iter().map(|p| format!("hooks.{}", p.as_str())));
    out.sort();
    out.dedup();
    out
}

/// Optimal string alignment distance: edits, with a swap of two neighbours as one.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = v;
        }
    }
    d[a.len()][b.len()]
}

/// Up to 3 known names close to `name`: a few edits away, or the same last part.
pub(crate) fn suggest(name: &str, among: &[String]) -> Vec<String> {
    let last = |s: &str| s.rsplit('.').next().unwrap_or_default().to_owned();
    let max = 2.max(last(name).chars().count() / 3);
    let mut scored: Vec<(usize, &String)> = among
        .iter()
        .map(|c| (distance(name, c), c))
        .filter(|(d, c)| *d <= max || last(c) == last(name))
        .collect();
    scored.sort();
    scored.into_iter().take(3).map(|(_, c)| c.clone()).collect()
}

/// An error for each unknown name in `table`, and for each table field that holds a value.
pub(super) fn check_names(table: &toml::Table) -> Vec<FieldError> {
    let mut errors = Vec::new();
    walk(&mut Vec::new(), table, &candidates(), &mut errors);
    errors
}

fn walk<'a>(
    segs: &mut Vec<&'a str>,
    table: &'a toml::Table,
    among: &[String],
    errors: &mut Vec<FieldError>,
) {
    for (key, value) in table {
        segs.push(key);
        let name = segs.join(".");
        match lookup(segs) {
            Lookup::Leaf | Lookup::Open => {}
            Lookup::Table => match value.as_table() {
                Some(t) => walk(segs, t, among, errors),
                None => errors.push(FieldError::new(
                    &name,
                    Some(value),
                    "must be a table",
                    Some(format!("[{name}]")),
                )),
            },
            Lookup::Unknown(why) => {
                let close = suggest(&name, among);
                let valid = (!close.is_empty()).then(|| close.join(", "));
                let problem = why.unwrap_or("unknown field");
                errors.push(FieldError::new(&name, Some(value), problem, valid));
            }
        }
        segs.pop();
    }
}

/// Every field of `def` by dotted name, with its value, for `diff`.
pub(super) fn leaves(def: &Definition) -> BTreeMap<String, Json> {
    let mut out = BTreeMap::new();
    let json = serde_json::to_value(def).unwrap_or(Json::Null);
    flatten(&mut Vec::new(), &json, &mut out);
    out
}

fn flatten<'a>(segs: &mut Vec<&'a str>, v: &'a Json, out: &mut BTreeMap<String, Json>) {
    match v {
        Json::Object(map) if segs.is_empty() || lookup(segs) != Lookup::Leaf => {
            for (k, v) in map {
                segs.push(k);
                flatten(segs, v, out);
                segs.pop();
            }
        }
        _ => {
            out.insert(segs.join("."), v.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_counts_a_swap_as_one_edit() {
        assert_eq!(distance("enabeld", "enabled"), 1);
        assert_eq!(distance("", "abc"), 3);
        assert_eq!(distance("abc", "abc"), 0);
        assert_eq!(distance("kitten", "sitting"), 3);
    }

    #[test]
    fn suggests_close_names_first_and_at_most_three() {
        let among = candidates();
        assert_eq!(suggest("tools.enabeld", &among)[0], "tools.enabled");
        let timeout = suggest("timeout", &among);
        assert!(timeout.len() <= 3);
        assert!(timeout.iter().all(|s| s.ends_with("timeout")), "{timeout:?}");
        assert_eq!(suggest("zzzzzzzzzzzzzzzzzzzz", &among), Vec::<String>::new());
    }

    #[test]
    fn looks_up_patterns() {
        assert_eq!(lookup(&["hooks", "pre_step"]), Lookup::Leaf);
        assert_eq!(lookup(&["hooks", "pre_stop"]), Lookup::Unknown(None));
        assert_eq!(lookup(&["channels", "slack"]), Lookup::Table);
        assert_eq!(lookup(&["channels", "slack", "allow_from"]), Lookup::Leaf);
        assert_eq!(lookup(&["channels", "slack", "token"]), Lookup::Open);
        assert_eq!(lookup(&["channels", "web"]), Lookup::Table);
        assert_eq!(lookup(&["channels", "web", "max_text"]), Lookup::Leaf);
        assert_eq!(lookup(&["channels", "web", "allow_from"]), Lookup::Leaf);
        assert_eq!(lookup(&["channels", "web", "token"]), Lookup::Open);
        assert_eq!(lookup(&["channels", "cli", "token"]), Lookup::Unknown(None));
        assert!(matches!(lookup(&["channels", "cli", "allow_from"]), Lookup::Unknown(Some(_))));
        assert_eq!(lookup(&["channels", "irc"]), Lookup::Unknown(None));
        assert_eq!(lookup(&["tools", "bash"]), Lookup::Table);
        assert_eq!(lookup(&["thinking"]), Lookup::Leaf);
        assert_eq!(lookup(&["reasoning"]), Lookup::Leaf);
    }
}
