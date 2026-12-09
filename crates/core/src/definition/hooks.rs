//! `hooks.<point>`: lists of hook tables (`core/hooks.md`, "Definition").
//! Path checks on disk are the caller's (`agentd/startup.md`).

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use toml::Value;

use super::read::Reader;
use super::schema::suggest;
use crate::units;

/// A hook point (`core/hooks.md`, "Hook points").
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookPoint {
    PreStep,
    PostStep,
    OnReceive,
    OnIdle,
    OnStart,
    OnStop,
    PreCompaction,
    PostCompaction,
}

impl HookPoint {
    /// Every point, in the order of the spec table.
    pub const ALL: [Self; 8] = [
        Self::PreStep,
        Self::PostStep,
        Self::OnReceive,
        Self::OnIdle,
        Self::OnStart,
        Self::OnStop,
        Self::PreCompaction,
        Self::PostCompaction,
    ];

    /// The name in a definition, for example `pre_step`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PreStep => "pre_step",
            Self::PostStep => "post_step",
            Self::OnReceive => "on_receive",
            Self::OnIdle => "on_idle",
            Self::OnStart => "on_start",
            Self::OnStop => "on_stop",
            Self::PreCompaction => "pre_compaction",
            Self::PostCompaction => "post_compaction",
        }
    }

    /// The point with this definition name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == name)
    }

    /// The verdicts a gate hook at this point can give. Empty for a notify point.
    #[must_use]
    pub fn verdicts(self) -> &'static [&'static str] {
        match self {
            Self::PreStep => &["allow", "block"],
            Self::PostStep => &["allow", "replace"],
            Self::OnReceive => &["allow", "wake", "defer", "drop", "replace"],
            Self::OnIdle => &["allow", "continue"],
            _ => &[],
        }
    }

    /// The `on_error` verdict when a hook does not set one. `None` for a notify point.
    #[must_use]
    pub fn default_on_error(self) -> Option<&'static str> {
        match self {
            Self::PreStep => Some("block"),
            Self::PostStep | Self::OnReceive | Self::OnIdle => Some("allow"),
            _ => None,
        }
    }
}

/// One hook table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hook {
    /// Unique per point.
    pub name: String,
    /// The executable and its arguments. Empty for a JS hook, else not empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cmd: Vec<String>,
    /// The source of a JS hook (`core/hooks.md`, "JS hooks"): exactly one
    /// of `cmd` and `js` is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub js: Option<String>,
    /// Filters; every one that is set must match.
    #[serde(rename = "match")]
    pub matcher: HookMatch,
    /// The hook's own timeout, or `hooks.timeout`.
    #[serde(with = "units::duration")]
    pub timeout: Duration,
    /// The verdict on an error: the hook's own or the point's default. `None` at a notify point.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_error: Option<String>,
}

/// `match` of a hook (`core/hooks.md`, "Match"). `None`: no filter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HookMatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<String>>,
}

const HOOK_KEYS: [&str; 6] = ["name", "cmd", "js", "match", "timeout", "on_error"];
const MATCH_KEYS: [&str; 3] = ["tools", "steps", "sources"];
const JS_EXAMPLE: &str = "'''return { verdict: \"allow\" };'''";
const EXAMPLE: &str =
    "[[hooks.pre_step]] with name = \"no-rm-rf\" and cmd = [\"/opt/hooks/no-rm-rf\"]";

/// Reads every `hooks.<point>` list. `timeout` is the resolved `hooks.timeout`.
pub(super) fn read(r: &mut Reader<'_>, timeout: Duration) -> BTreeMap<HookPoint, Vec<Hook>> {
    let mut out = BTreeMap::new();
    for point in HookPoint::ALL {
        let name = format!("hooks.{}", point.as_str());
        let Some(v) = r.get(&name).cloned() else { continue };
        let Some(items) = v.as_array() else {
            r.fail(&name, Some(&v), "must be a list of hook tables", EXAMPLE);
            continue;
        };
        let mut hooks: Vec<Hook> = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let at = format!("{name}[{i}]");
            if let Some(hook) = one(r, point, &at, item, timeout) {
                if !hook.name.is_empty() && hooks.iter().any(|h| h.name == hook.name) {
                    let v = Value::String(hook.name.clone());
                    r.fail(
                        &format!("{at}.name"),
                        Some(&v),
                        "is not unique in this point",
                        "a new name",
                    );
                }
                hooks.push(hook);
            }
        }
        out.insert(point, hooks);
    }
    out
}

fn unknown_keys(r: &mut Reader<'_>, at: &str, t: &toml::Table, known: &[&str]) {
    let among: Vec<String> = known.iter().map(|k| format!("{at}.{k}")).collect();
    for (k, v) in t {
        if !known.contains(&k.as_str()) {
            let name = format!("{at}.{k}");
            let close = suggest(&name, &among);
            let valid = if close.is_empty() { known.join(", ") } else { close.join(", ") };
            r.fail(&name, Some(v), "unknown field", valid);
        }
    }
}

fn one(
    r: &mut Reader<'_>,
    point: HookPoint,
    at: &str,
    v: &Value,
    timeout: Duration,
) -> Option<Hook> {
    let Some(t) = v.as_table() else {
        r.fail(at, Some(v), "must be a hook table", EXAMPLE);
        return None;
    };
    unknown_keys(r, at, t, &HOOK_KEYS);
    let field = |k: &str| format!("{at}.{k}");
    let name = if let Some(v) = t.get("name") {
        r.string_in(&field("name"), v, "\"no-rm-rf\"").unwrap_or_default()
    } else {
        r.fail(&field("name"), None, "is required and not set", "\"no-rm-rf\"");
        String::new()
    };
    let (cmd, js) = run(r, point, &name, at, t);
    let matcher = t.get("match").map(|m| read_match(r, &field("match"), m)).unwrap_or_default();
    let timeout =
        t.get("timeout").and_then(|v| r.duration_in(&field("timeout"), v)).unwrap_or(timeout);
    let on_error = match t.get("on_error") {
        None => point.default_on_error().map(str::to_owned),
        Some(v) => {
            let s = r.string_in(&field("on_error"), v, "\"allow\"");
            // `replace` needs a new output, which an error does not give.
            let verdicts: Vec<&str> =
                point.verdicts().iter().copied().filter(|v| *v != "replace").collect();
            let ok = s.as_deref().is_some_and(|s| verdicts.contains(&s));
            if s.is_some() && !ok {
                let valid = if verdicts.is_empty() {
                    "no on_error: a notify hook has no verdict".to_owned()
                } else {
                    verdicts.join(", ")
                };
                r.fail(&field("on_error"), Some(v), "is not a verdict of this point", valid);
            }
            s.or_else(|| point.default_on_error().map(str::to_owned))
        }
    };
    Some(Hook { name, cmd, js, matcher, timeout, on_error })
}

/// `cmd` or `js`: exactly one, and `js` only at a gate point.
fn run(
    r: &mut Reader<'_>,
    point: HookPoint,
    name: &str,
    at: &str,
    t: &toml::Table,
) -> (Vec<String>, Option<String>) {
    let field = |k: &str| format!("{at}.{k}");
    let js = t.get("js").and_then(|v| r.string_in(&field("js"), v, JS_EXAMPLE));
    let cmd = match t.get("cmd") {
        Some(v) => {
            let cmd = r.list_in(&field("cmd"), v, "[\"/opt/hooks/no-rm-rf\", \"--strict\"]");
            if cmd.as_ref().is_some_and(Vec::is_empty) {
                r.fail(
                    &field("cmd"),
                    Some(v),
                    "must name an executable",
                    "[\"/opt/hooks/no-rm-rf\"]",
                );
            }
            cmd.unwrap_or_default()
        }
        None if t.contains_key("js") => Vec::new(),
        None => {
            let valid = "cmd = [\"/opt/hooks/no-rm-rf\"], or js = the source of a JS hook";
            r.fail(&field("cmd"), None, "is required and not set", valid);
            Vec::new()
        }
    };
    let hook = format!("hooks.{} {name:?}", point.as_str());
    // The source is left out of these errors: it can be long.
    if t.contains_key("js") && t.contains_key("cmd") {
        r.fail(&field("js"), None, &format!("{hook}: give cmd or js, not both"), "one of them");
    }
    if t.contains_key("js") && point.verdicts().is_empty() {
        let problem = format!(
            "{hook}: js is for the gate points (pre_step, post_step, on_receive, on_idle). \
             A notify hook needs cmd"
        );
        r.fail(&field("js"), None, &problem, "cmd = [\"/opt/hooks/notify\"]");
    }
    (cmd, js)
}

fn read_match(r: &mut Reader<'_>, at: &str, v: &Value) -> HookMatch {
    let Some(t) = v.as_table() else {
        r.fail(at, Some(v), "must be a table", "{ tools = [\"bash\"] }");
        return HookMatch::default();
    };
    unknown_keys(r, at, t, &MATCH_KEYS);
    let mut list =
        |k: &str, example: &str| t.get(k).and_then(|v| r.list_in(&format!("{at}.{k}"), v, example));
    let tools = list("tools", "[\"bash\"]");
    let steps = list("steps", "[\"model\", \"tool\"]");
    let sources = list("sources", "[\"slack\"]");
    if let Some(bad) = steps.iter().flatten().find(|s| !matches!(s.as_str(), "model" | "tool")) {
        let v = Value::String(bad.clone());
        r.fail(&format!("{at}.steps"), Some(&v), "is not a step kind", "model, tool");
    }
    HookMatch { tools, steps, sources }
}
