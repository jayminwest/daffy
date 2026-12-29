//! Builds a [`Definition`] from a TOML table. Each default is the one in the
//! owner spec's "Config" section; the owner is named next to each group.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value as Json;
use toml::Value;

use super::read::Reader;
use super::{
    Background, Bash, Channels, Children, CliChannel, Codemode, Compaction, Context, Definition,
    DefinitionSync, Family, FieldError, Files, Hooks, Limits, Loop, Operator, Plugins, Provider,
    Replication, RequireView, State, Tools, hooks,
};
use crate::channels::Address;
use crate::fleet::AgentName;
use crate::units::{Percent, Size};

const KB: u64 = 1 << 10;
const MB: u64 = 1 << 20;
const GB: u64 = 1 << 30;

/// `tools.enabled` by default (`core/tools.md`); M2 adds `search`, M5
/// `codemode` and `search_tools` (G8).
pub(super) const DEFAULT_TOOLS: [&str; 11] = [
    "read",
    "write",
    "edit",
    "bash",
    "send",
    "set_timer",
    "cancel_timer",
    "list_timers",
    "search",
    "codemode",
    "search_tools",
];

const fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

/// What is wrong with `name`: an agent's `[a-z0-9-]+`, or a subagent's
/// `<parent>/<name>` whose `<name>` does not start with `sub-` (A24).
fn name_problem(name: &str) -> Option<&'static str> {
    let word = AgentName::is_valid;
    match name.split_once('/') {
        _ if name.is_empty() => None,
        None if word(name) => None,
        Some((parent, child)) if word(parent) && word(child) => child
            .starts_with("sub-")
            .then_some("may not start a subagent's name with sub-: sub- marks a subsession's path"),
        _ => Some("may use only a-z, 0-9 and -, and one / after the parent's name"),
    }
}

/// `core/hooks.md`.
fn hook_config(r: &mut Reader<'_>) -> Hooks {
    let timeout = r.duration("hooks.timeout", secs(5));
    Hooks {
        points: hooks::read(r, timeout),
        timeout,
        idle_max_continues: r.int("hooks.idle_max_continues", 3u32),
        path: r.string(
            "hooks.path",
            "/run/current-system/sw/bin:/usr/bin:/bin",
            "\"/usr/bin:/bin\"",
        ),
    }
}

/// `core/context.md`, "Context function".
fn context(r: &mut Reader<'_>) -> Context {
    Context {
        js: r.opt_string("context.js", "'''return { system: input.default };'''"),
        timeout: r.duration("context.timeout", secs(5)),
    }
}

pub(super) fn build(root: &toml::Table, errors: &mut Vec<FieldError>) -> Definition {
    let mut r = Reader { root, errors };
    let name = r.required("name", "\"pm\"");
    if let Some(problem) = name_problem(&name) {
        let v = Value::String(name.clone());
        r.fail("name", Some(&v), problem, "\"pm\", \"build-bot-2\", a subagent's \"pm/lead\"");
    }
    // core/context.md
    let identity = r.required("identity", "\"You are pm. ...\"");
    let model = r.required("model", "\"anthropic/claude-opus-5.5\"");
    let role = r.string("role", "", "\"project manager for Daffy\"");
    let thinking = r.get("thinking").cloned().and_then(|v| thinking(&mut r, &v));
    let max_tokens = r.int("max_tokens", 32_000u32);
    let cache_ttl = cache_ttl(&mut r);
    let timezone = checked(&mut r, "timezone", "UTC", is_zone, "\"UTC\", \"America/Los_Angeles\"");
    let version = r.opt_int::<u64>("version");
    let provider = provider(&mut r, &name);
    let tools = tools(&mut r);
    let mut channels = channels(&mut r);
    let address = r.opt_string("operator.address", "\"cli\"");
    let address = address.filter(|a| address_ok(&mut r, "operator.address", a));
    let operator = Operator { address, slack: operator_slack(&mut r, &channels) };
    slack_allow_from(&mut channels, &operator);
    let hooks = hook_config(&mut r);
    let state = State { path: path(&mut r, "state.path", "~/state.md") };
    // agentd/files.md
    let files = Files {
        require_view: require_view(&mut r),
        git: r.bool("files.git", true),
        max_hash_bytes: r.size("files.max_hash_bytes", Size(100 * MB)),
    };
    // agentd/loop.md
    let loop_ = Loop {
        max_parallel: r.int("loop.max_parallel", 8u32),
        stop_grace: r.duration("loop.stop_grace", secs(10)),
    };
    let compaction = compaction(&mut r);
    let limits = limits(&mut r);
    // fleetd/definitions.md (M3)
    let definition = DefinitionSync {
        sync_wait: r.duration("definition.sync_wait", secs(60)),
        retry: r.duration("definition.retry", secs(10)),
        check_every: r.duration("definition.check_every", secs(60)),
    };
    // agentd/replication.md (M3)
    let replication = Replication {
        heartbeat: r.duration("replication.heartbeat", secs(30)),
        batch_bytes: r.size("replication.batch_bytes", Size(MB)),
        lag_alert: r.duration("replication.lag_alert", secs(120)),
    };
    let children = children(&mut r, &model, &provider.upstream);
    let context = context(&mut r);
    Definition {
        name,
        role,
        identity,
        model,
        thinking,
        max_tokens,
        cache_ttl,
        timezone,
        version,
        provider,
        tools,
        channels,
        operator,
        hooks,
        // core/harness.md
        plugins: Plugins { memory_max: r.size("plugins.memory_max", Size(64 * MB)) },
        state,
        files,
        loop_,
        compaction,
        limits,
        definition,
        replication,
        children,
        context,
    }
}

/// core/children.md (M7)
fn children(r: &mut Reader<'_>, model: &str, upstream: &str) -> Children {
    let models = r
        .get("children.models")
        .cloned()
        .and_then(|v| r.list_in("children.models", &v, "[\"anthropic/claude-sonnet-5.5\"]"));
    let own = [model.to_owned()];
    let upstreams = upstreams(r, models.as_deref().unwrap_or(&own), model, upstream);
    Children {
        max_subsessions: r.int("children.max_subsessions", 4u32),
        max_subagents: r.int("children.max_subagents", 3u32),
        result_max: r.int("children.result_max", 8000u64),
        models,
        upstreams,
        worktree: r.bool("children.worktree", true),
    }
}

/// `children.upstreams`: `<model> = <upstream>` for a child model that
/// `provider.upstream` does not serve. Each model is one of `models`; the
/// agent's own `model` is pinned by `provider.upstream` alone.
fn upstreams(
    r: &mut Reader<'_>,
    models: &[String],
    model: &str,
    upstream: &str,
) -> BTreeMap<String, String> {
    const NAME: &str = "children.upstreams";
    let mut out = BTreeMap::new();
    let Some(v) = r.get(NAME).cloned() else { return out };
    let Some(table) = v.as_table() else {
        let example = "{ \"deepseek/deepseek-v4.1-flash-1017\" = \"deepinfra/fp8\" }";
        r.fail(NAME, Some(&v), "must be a table of <model> = <upstream>", example);
        return out;
    };
    for (m, u) in table {
        let name = format!("{NAME}.\"{m}\"");
        match u.as_str().filter(|u| !u.trim().is_empty()) {
            None => {
                r.fail(&name, Some(u), "must be an OpenRouter provider slug", "\"deepinfra/fp8\"");
            }
            Some(u) if m == model && u != upstream => r.fail(
                &name,
                Some(&Value::String(u.to_owned())),
                "pins the agent's own model, which provider.upstream pins",
                format!("{upstream:?}, or leave it out"),
            ),
            Some(_) if m != model && !models.contains(m) => r.fail(
                &name,
                Some(u),
                "names a model that is not in children.models",
                format!("one of {}", models.join(", ")),
            ),
            Some(u) => {
                out.insert(m.clone(), u.to_owned());
            }
        }
    }
    out
}

fn thinking(r: &mut Reader<'_>, v: &Value) -> Option<Json> {
    if v.is_table() {
        return serde_json::to_value(v).ok();
    }
    r.fail(
        "thinking",
        Some(v),
        "must be a table",
        "the provider's object, which depends on the model, for example \
         { type = \"adaptive\" } or { type = \"enabled\", budget_tokens = 16000 }, \
         or leave it out",
    );
    None
}

fn cache_ttl(r: &mut Reader<'_>) -> Duration {
    let default = secs(3600);
    let Some(v) = r.get("cache_ttl").cloned() else { return default };
    match r.duration_in("cache_ttl", &v) {
        Some(d) if d == secs(300) || d == secs(3600) => d,
        Some(_) => {
            r.fail("cache_ttl", Some(&v), "must be 5 minutes or 1 hour", "\"5m\", \"1h\"");
            default
        }
        None => default,
    }
}

/// `files.require_view`: `true` or `"always"`, `"stale"`, `false` or
/// `"off"` (`agentd/files.md`, "guard"). `Always` by default.
fn require_view(r: &mut Reader<'_>) -> RequireView {
    let Some(v) = r.get("files.require_view").cloned() else {
        return RequireView::Always;
    };
    let mode = match &v {
        Value::Boolean(true) => Some(RequireView::Always),
        Value::Boolean(false) => Some(RequireView::Off),
        Value::String(s) => match s.as_str() {
            "always" => Some(RequireView::Always),
            "stale" => Some(RequireView::Stale),
            "off" => Some(RequireView::Off),
            _ => None,
        },
        _ => None,
    };
    mode.unwrap_or_else(|| {
        r.fail(
            "files.require_view",
            Some(&v),
            "is not a setting",
            "\"always\", \"stale\", \"off\", or true, false",
        );
        RequireView::Always
    })
}

/// A string field that `ok` accepts.
fn checked(
    r: &mut Reader<'_>,
    name: &str,
    default: &str,
    ok: fn(&str) -> bool,
    valid: &str,
) -> String {
    let s = r.string(name, default, valid);
    if ok(&s) {
        return s;
    }
    let v = r.get(name).cloned();
    r.fail(name, v.as_ref(), "is not valid", valid);
    default.to_owned()
}

/// An IANA zone name by shape: `UTC`, or `Area/Location`. The tz database
/// check is the time module's.
fn is_zone(s: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))
    };
    s == "UTC"
        || (s.contains('/') && s.split('/').all(part) && s.as_bytes()[0].is_ascii_uppercase())
}

fn is_url(s: &str) -> bool {
    ["https://", "http://"].iter().any(|p| s.strip_prefix(p).is_some_and(|h| !h.is_empty()))
}

/// An address by shape ([`Address::parse`], `core/channels.md`). `operator`
/// cannot be `operator.address`: it would resolve to itself.
fn address_ok(r: &mut Reader<'_>, name: &str, a: &str) -> bool {
    let ok = Address::parse(a).is_ok_and(|p| !(name == "operator.address" && p.is_operator()));
    if !ok {
        let v = Value::String(a.to_owned());
        r.fail(name, Some(&v), "is not an address", "\"cli\", \"slack:#daffy\", \"agent:pm\"");
    }
    ok
}

fn path(r: &mut Reader<'_>, name: &str, default: &str) -> PathBuf {
    let s = r.string(name, default, "\"~/state.md\"");
    if s.is_empty() {
        let v = r.get(name).cloned();
        r.fail(name, v.as_ref(), "must not be empty", format!("\"{default}\""));
        return PathBuf::from(default);
    }
    PathBuf::from(s)
}

/// core/provider.md
fn provider(r: &mut Reader<'_>, name: &str) -> Provider {
    Provider {
        base_url: checked(
            r,
            "provider.base_url",
            "https://openrouter.ai/api/v1",
            is_url,
            "\"https://openrouter.ai/api/v1\"",
        ),
        upstream: r.required("provider.upstream", "\"anthropic\""),
        session_id: r.string("provider.session_id", &format!("daffy-{name}"), "\"daffy-pm\""),
        connect_timeout: r.duration("provider.connect_timeout", secs(10)),
        idle_timeout: r.duration("provider.idle_timeout", secs(120)),
        total_timeout: r.duration("provider.total_timeout", secs(15 * 60)),
        bytes_per_token: r.int("provider.bytes_per_token", 3u32),
    }
}

/// core/tools.md, core/step.md, core/codemode.md
fn tools(r: &mut Reader<'_>) -> Tools {
    Tools {
        enabled: r.list("tools.enabled", &DEFAULT_TOOLS, "[\"read\", \"bash\"]"),
        workdir: path(r, "tools.workdir", "~"),
        bash: Bash {
            timeout: r.duration("tools.bash.timeout", secs(120)),
            max_timeout: r.duration("tools.bash.max_timeout", secs(600)),
        },
        background: Background {
            max_runtime: r.duration("tools.background.max_runtime", secs(24 * 3600)),
            memory_max: r.size("tools.background.memory_max", Size(GB)),
            cpu_quota: r.percent("tools.background.cpu_quota", Percent(100)),
        },
        codemode: Codemode {
            timeout: r.duration("tools.codemode.timeout", secs(300)),
            memory_max: r.size("tools.codemode.memory_max", Size(256 * MB)),
            max_calls: r.int("tools.codemode.max_calls", 100u32),
            parallel: r.int("tools.codemode.parallel", 4u32),
        },
    }
}

/// core/channels.md, agentd/channels/cli.md, core/inbox.md
fn channels(r: &mut Reader<'_>) -> Channels {
    let send_to = r.list("channels.send_to", &[], "[\"slack:#daffy\"]");
    let send_to = send_to.into_iter().filter(|a| address_ok(r, "channels.send_to", a)).collect();
    let mut families = BTreeMap::new();
    for fam in super::CHANNEL_FAMILIES.into_iter().filter(|f| *f != "cli") {
        let Some(t) = r.get(&format!("channels.{fam}")).and_then(Value::as_table).cloned() else {
            continue;
        };
        let name = format!("channels.{fam}.allow_from");
        let allow_from = t.get("allow_from").and_then(|v| r.list_in(&name, v, "[\"U0123\"]"));
        let settings = t
            .iter()
            .filter(|(k, _)| *k != "allow_from")
            .filter_map(|(k, v)| Some((k.clone(), serde_json::to_value(v).ok()?)))
            .collect();
        families.insert(fam.to_owned(), Family { allow_from, settings });
    }
    Channels {
        enabled: r.list("channels.enabled", &["cli"], "[\"cli\"]"),
        send_to,
        down_alert: r.duration("channels.down_alert", secs(300)),
        ambient_wake: r.opt_duration("channels.ambient_wake"),
        cli: CliChannel {
            max_text: r.size("channels.cli.max_text", Size(100 * KB)),
            follow_buffer: r.int("channels.cli.follow_buffer", 10_000u32),
        },
        families,
    }
}

/// agentd/channels/slack.md: the operator's Slack user id, required when
/// `slack` is enabled.
fn operator_slack(r: &mut Reader<'_>, channels: &Channels) -> Option<String> {
    const NAME: &str = "operator.slack";
    const VALID: &str = "a Slack user id like \"U0123\"";
    let id = r.opt_string(NAME, "\"U0123\"");
    let is_id = |s: &str| {
        s.len() > 1
            && s.starts_with(['U', 'W'])
            && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    };
    match id {
        Some(s) if !is_id(&s) => {
            let v = r.get(NAME).cloned();
            r.fail(NAME, v.as_ref(), "is not a Slack user id", VALID);
            None
        }
        None if channels.enabled.iter().any(|f| f == "slack") => {
            r.fail(NAME, None, "is required when slack is enabled", VALID);
            None
        }
        id => id,
    }
}

/// `agentd/channels/slack.md`, "`allow_from`": not set, `slack` takes the
/// operator and every fleet agent.
fn slack_allow_from(channels: &mut Channels, operator: &Operator) {
    let Some(id) = &operator.slack else { return };
    let slack = channels.families.entry("slack".to_owned()).or_default();
    slack.allow_from.get_or_insert_with(|| vec![id.clone(), crate::inbox::AGENTS.to_owned()]);
}

/// core/compaction.md. Invariant 5 needs `keep_tokens < compact_at <
/// max_tokens`: a kept tail of `compact_at` tokens or more leaves the new
/// context over the threshold, and a threshold at the ceiling leaves no
/// room for the fork.
fn compaction(r: &mut Reader<'_>) -> Compaction {
    let c = compaction_fields(r);
    let pairs = [
        ("compaction.compact_at", c.compact_at, "compaction.max_tokens", c.max_tokens),
        ("compaction.keep_tokens", c.keep_tokens, "compaction.compact_at", c.compact_at),
    ];
    for (name, value, upper, limit) in pairs {
        if value >= limit {
            let v = r.get(name).cloned();
            let problem = format!("is not under {upper} ({limit})");
            r.fail(name, v.as_ref(), &problem, format!("under {limit}, or a larger {upper}"));
        }
    }
    c
}

fn compaction_fields(r: &mut Reader<'_>) -> Compaction {
    Compaction {
        max_tokens: r.int("compaction.max_tokens", 300_000u64),
        compact_at: r.int("compaction.compact_at", 267_000u64),
        keep_tokens: r.int("compaction.keep_tokens", 20_000u64),
        idle_min_tokens: r.int("compaction.idle_min_tokens", 50_000u64),
        max_steps: r.int("compaction.max_steps", 30u32),
        max_failures: r.int("compaction.max_failures", 3u32),
        prompt: r.opt_string("compaction.prompt", "\"Update state.md, then write a <handoff>.\""),
    }
}

/// core/log.md, core/inbox.md, core/compaction.md, core/state.md, core/step.md, agentd/loop.md
fn limits(r: &mut Reader<'_>) -> Limits {
    Limits {
        tool_output_lines: r.int("limits.tool_output_lines", 2000u32),
        tool_output_bytes: r.size("limits.tool_output_bytes", Size(50 * KB)),
        blob_threshold: r.size("limits.blob_threshold", Size(4 * KB)),
        disk_alert: r.percent("limits.disk_alert", Percent(10)),
        envelope_items: r.int("limits.envelope_items", 100u32),
        envelope_bytes: r.size("limits.envelope_bytes", Size(50 * KB)),
        handoff_bytes: r.size("limits.handoff_bytes", Size(8 * KB)),
        state_bytes: r.size("limits.state_bytes", Size(24 * KB)),
        search_results: r.int("limits.search_results", 10u32),
        poison: r.int("limits.poison", 3u32),
        fleetd_wait: r.duration("limits.fleetd_wait", secs(600)),
        upstream_wait: r.duration("limits.upstream_wait", secs(300)),
        model_retries: r.int("limits.model_retries", 5u32),
        turn_steps: r.opt_int("limits.turn_steps"),
        daily_cost: r.opt_usd("limits.daily_cost"),
        budget_resume: checked(
            r,
            "limits.budget_resume",
            "operator",
            |s| matches!(s, "operator" | "auto"),
            "\"operator\", \"auto\"",
        ),
    }
}
