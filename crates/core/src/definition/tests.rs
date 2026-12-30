use std::time::Duration;

use super::*;

/// The M0 example of `agentd/definition.md`.
const M0: &str = r#"
name = "pm"
role = "project manager for Daffy"
identity = """
You are pm. ...
"""
model = "anthropic/claude-opus-5.5"
timezone = "America/Los_Angeles"

[provider]
upstream = "anthropic"

[operator]
address = "cli"
"#;

/// Every default, written out from each owner spec's "Config" section.
const DEFAULTS: &str = r#"
max_tokens = 32000
cache_ttl = "1h"

[provider]
base_url = "https://openrouter.ai/api/v1"
session_id = "daffy-pm"
connect_timeout = "10s"
idle_timeout = "120s"
total_timeout = "15m"
bytes_per_token = 3

[tools]
enabled = ["read","write","edit","bash","send","set_timer","cancel_timer","list_timers","search","codemode","search_tools"]
workdir = "~"
bash = { timeout = "120s", max_timeout = "600s" }
background = { max_runtime = "24h", memory_max = "1GB", cpu_quota = "100%" }

[channels]
enabled = ["cli"]
send_to = []
down_alert = "5m"
cli = { max_text = "100KB", follow_buffer = 10000 }

[channels.web]
max_text = "64KB"
allow_from = ["operator", "agents"]

[hooks]
timeout = "5s"
idle_max_continues = 3
path = "/run/current-system/sw/bin:/usr/bin:/bin"

[state]
path = "~/state.md"

[files]
require_view = true
git = true
max_hash_bytes = "100MB"

[loop]
max_parallel = 8
stop_grace = "10s"

[compaction]
max_tokens = 300000
compact_at = 267000
keep_tokens = 20000
idle_min_tokens = 50000
max_steps = 30
max_failures = 3

[limits]
tool_output_lines = 2000
tool_output_bytes = "50KB"
blob_threshold = "4KB"
disk_alert = "10%"
envelope_items = 100
envelope_bytes = "50KB"
handoff_bytes = "8KB"
state_bytes = "24KB"
search_results = 10
poison = 3
fleetd_wait = "10m"
upstream_wait = "5m"
model_retries = 5
"#;

/// The M0 example with `extra` added to its top level and `[provider]` table.
fn with(top: &str, provider: &str) -> String {
    M0.replacen("name = \"pm\"", &format!("{top}\nname = \"pm\""), 1).replacen(
        "upstream = \"anthropic\"",
        &format!("upstream = \"anthropic\"\n{provider}"),
        1,
    )
}

/// The M0 example plus `tail` at the end (inside `[operator]` unless `tail` opens a table).
fn plus(tail: &str) -> String {
    format!("{M0}\n{tail}\n")
}

fn errors(text: &str) -> Vec<String> {
    parse(text).unwrap_err().iter().map(ToString::to_string).collect()
}

#[test]
fn a_duration_with_no_unit_says_a_unit_is_needed_and_shows_one() {
    let e = errors(&plus("[tools.bash]\ntimeout = 120"));
    assert_eq!(e, ["tools.bash.timeout = 120: a duration needs a unit. Valid: \"120s\"."]);
    let e = errors(&plus("[tools.bash]\ntimeout = \"120\""));
    assert_eq!(e, ["tools.bash.timeout = \"120\": a duration needs a unit. Valid: \"120s\"."]);
}

#[test]
fn ambient_wake_is_off_by_default_or_a_duration() {
    assert_eq!(parse(M0).unwrap().channels.ambient_wake, None);
    let at = |v: &str| plus(&format!("[channels]\nambient_wake = {v}"));
    assert_eq!(parse(&at("\"off\"")).unwrap().channels.ambient_wake, None);
    let def = parse(&at("\"10m\"")).unwrap();
    assert_eq!(def.channels.ambient_wake, Some(std::time::Duration::from_secs(600)));
    let e = errors(&at("10"));
    assert_eq!(e, ["channels.ambient_wake = 10: a duration needs a unit. Valid: \"10s\"."]);
}

#[test]
fn sizes_take_units_of_1024_bytes() {
    let def = parse(&plus("[limits]\nenvelope_bytes = \"50KB\"")).unwrap();
    assert_eq!(def.limits.envelope_bytes.bytes(), 51_200);
    let def = parse(&plus("[limits]\nenvelope_bytes = 1234")).unwrap();
    assert_eq!(def.limits.envelope_bytes.bytes(), 1234);
    let e = errors(&plus("[limits]\nenvelope_bytes = \"50\""));
    assert_eq!(e, ["limits.envelope_bytes = \"50\": a size needs a unit. Valid: 50 or \"50KB\"."]);
}

#[test]
fn compaction_sizes_that_cannot_end_under_the_threshold_are_errors() {
    // Invariant 5 of core/compaction.md: keep_tokens < compact_at < max_tokens.
    let e = errors(&plus("[compaction]\ncompact_at = 4000\nkeep_tokens = 4000"));
    assert_eq!(
        e,
        ["compaction.keep_tokens = 4000: is not under compaction.compact_at (4000). \
          Valid: under 4000, or a larger compaction.compact_at."]
    );
    let e = errors(&plus("[compaction]\ncompact_at = 10"));
    assert_eq!(
        e,
        ["compaction.keep_tokens: is not under compaction.compact_at (10). \
          Valid: under 10, or a larger compaction.compact_at."]
    );
    let e = errors(&plus("[compaction]\nmax_tokens = 1000\ncompact_at = 1000\nkeep_tokens = 1"));
    assert_eq!(
        e,
        ["compaction.compact_at = 1000: is not under compaction.max_tokens (1000). \
          Valid: under 1000, or a larger compaction.max_tokens."]
    );
    assert!(parse(&plus("[compaction]\ncompact_at = 4001\nkeep_tokens = 4000")).is_ok());
}

#[test]
fn a_percent_with_no_unit_shows_one() {
    let e = errors(&plus("[limits]\ndisk_alert = 10"));
    assert_eq!(e, ["limits.disk_alert = 10: a percent needs a unit. Valid: \"10%\"."]);
}

#[test]
fn an_unknown_field_names_close_known_fields() {
    let e = parse(&plus("[tools]\nenabeld = [\"bash\"]")).unwrap_err();
    assert_eq!(e.len(), 1);
    assert_eq!(e[0].field, "tools.enabeld");
    assert_eq!(e[0].problem, "unknown field");
    assert!(e[0].valid.as_deref().unwrap().starts_with("tools.enabled"), "{}", e[0]);
    assert!(e[0].valid.as_deref().unwrap().split(", ").count() <= 3);
}

#[test]
fn an_unknown_field_with_no_close_name_has_no_valid_part() {
    let e = errors(&with("qqqqqqqqqqqqqqqq = 1", ""));
    assert_eq!(e, ["qqqqqqqqqqqqqqqq = 1: unknown field."]);
}

#[test]
fn unknown_tables_families_and_hook_points_are_errors() {
    let e = errors(&plus("[channels.slak]\nallow_from = []"));
    assert!(
        e[0].starts_with(
            "channels.slak = { allow_from = [] }: unknown field. Valid: channels.slack"
        ),
        "{e:?}"
    );
    let e = errors(&plus("[[hooks.pre_stpe]]\nname = \"x\"\ncmd = [\"/x\"]"));
    assert!(e[0].contains("Valid: hooks.pre_step"), "{e:?}");
    let e = errors(&plus("[channels.cli]\nallow_from = [\"me\"]"));
    assert!(e[0].contains("does not apply to cli"), "{e:?}");
}

#[test]
fn the_m0_example_parses_and_every_other_field_has_its_default() {
    let def = parse(M0).unwrap();
    assert_eq!(def.name, "pm");
    assert_eq!(def.role, "project manager for Daffy");
    assert_eq!(def.identity, "You are pm. ...\n");
    assert_eq!(def.timezone, "America/Los_Angeles");
    assert_eq!(def.provider.upstream, "anthropic");
    assert_eq!(def.operator.address.as_deref(), Some("cli"));
    assert_eq!(def.thinking, None);
    assert_eq!(def.version, None);
    assert_eq!(def.compaction.prompt, None);
    assert_eq!(def.limits.turn_steps, None);
    assert!(def.hooks.points.is_empty());
    assert!(def.channels.families.is_empty());
}

#[test]
fn the_m0_example_equals_m0_with_every_default_written_out() {
    let def = parse(M0).unwrap();
    let head = M0.split("[provider]").next().unwrap();
    let defaults = DEFAULTS.replace("[provider]\n", "[provider]\nupstream = \"anthropic\"\n");
    let explicit = parse(&format!("{head}\n{defaults}\n[operator]\naddress = \"cli\"\n"));
    let explicit = explicit.map_err(|e| render(&e)).unwrap();
    assert_eq!(diff(&def, &explicit), Vec::<String>::new());
    assert_eq!(def, explicit);
    assert_eq!(def.tools.bash.timeout, Duration::from_secs(120));
    assert_eq!(def.limits.tool_output_bytes.bytes(), 51_200);
}

#[test]
fn children_default_to_the_agents_model_and_small_caps() {
    let def = parse(M0).unwrap();
    assert_eq!(def.child_models(), [def.model.as_str()]);
    assert_eq!((def.children.max_subsessions, def.children.max_subagents), (4, 3));
    assert_eq!(def.children.result_max, 8000);
    assert!(def.children.worktree);
    let def = parse(&plus("[children]\nmodels = [\"a/b\"]\nmax_subsessions = 8")).unwrap();
    assert_eq!(def.child_models(), ["a/b"]);
    assert_eq!(def.children.max_subsessions, 8);
    assert_eq!(errors(&plus("[children]\nmodels = \"a/b\"")).len(), 1);
}

#[test]
fn required_fields_are_errors_when_missing_or_empty() {
    let e = errors("role = \"x\"\n");
    assert_eq!(
        e,
        [
            "name: is required and not set. Valid: \"pm\".",
            "identity: is required and not set. Valid: \"You are pm. ...\".",
            "model: is required and not set. Valid: \"anthropic/claude-opus-5.5\".",
            "provider.upstream: is required and not set. Valid: \"anthropic\".",
        ]
    );
    let e = errors(&M0.replace("upstream = \"anthropic\"", "upstream = \"\""));
    assert_eq!(e, ["provider.upstream = \"\": must not be empty. Valid: \"anthropic\"."]);
}

#[test]
fn name_allows_only_lowercase_digits_and_dashes() {
    let e = errors(&M0.replace("name = \"pm\"", "name = \"PM 1\""));
    assert_eq!(
        e,
        [
            "name = \"PM 1\": may use only a-z, 0-9 and -, and one / after the parent's name. Valid: \"pm\", \"build-bot-2\", a subagent's \"pm/lead\"."
        ]
    );
    assert!(parse(&M0.replace("name = \"pm\"", "name = \"build-bot-2\"")).is_ok());
}

#[test]
fn every_problem_is_reported_at_once() {
    let text = plus(
        "[tools.bash]\ntimeout = 5\n[loop]\nmax_parallel = -1\nstop_grace = true\n[limits]\nfoo = 1",
    );
    let e = parse(&text).unwrap_err();
    let fields: Vec<&str> = e.iter().map(|e| e.field.as_str()).collect();
    assert_eq!(
        fields,
        ["limits.foo", "tools.bash.timeout", "loop.max_parallel", "loop.stop_grace"]
    );
    assert!(
        e[2].to_string().contains("must be a whole number. Valid: 0 to 4294967295"),
        "{}",
        e[2]
    );
    assert!(e[3].to_string().contains("must be a duration"), "{}", e[3]);
}

#[test]
fn wrong_types_name_the_field_and_a_valid_value() {
    let cases = [
        (with("max_tokens = \"many\"", ""), "max_tokens = \"many\": must be a whole number"),
        (
            with("cache_ttl = \"10m\"", ""),
            "cache_ttl = \"10m\": must be 5 minutes or 1 hour. Valid: \"5m\", \"1h\".",
        ),
        (with("thinking = \"on\"", ""), "thinking = \"on\": must be a table"),
        (M0.replace("America/Los_Angeles", "pst"), "timezone = \"pst\": is not valid"),
        (with("", "base_url = \"openrouter\""), "provider.base_url = \"openrouter\": is not valid"),
        (
            M0.replace("address = \"cli\"", "address = \"Slack:\""),
            "operator.address = \"Slack:\": is not an address",
        ),
        (
            M0.replace("address = \"cli\"", "address = \"operator\""),
            "operator.address = \"operator\": is not an address",
        ),
        (
            plus("[channels]\nsend_to = [\"slack:#a/\"]"),
            "channels.send_to = \"slack:#a/\": is not an address",
        ),
        (plus("[files]\ngit = \"yes\""), "files.git = \"yes\": must be true or false"),
        (
            plus("[tools]\nenabled = \"bash\""),
            "tools.enabled = \"bash\": must be a list of strings",
        ),
        (with("tools = 3", ""), "tools = 3: must be a table. Valid: [tools]."),
        ("name = \"pm\"\nname = \"x\"\n".to_owned(), "definition.toml: line 2 is not valid TOML"),
    ];
    for (text, want) in cases {
        let e = errors(&text);
        assert!(e.iter().any(|l| l.starts_with(want)), "want {want:?}, got {e:?}");
    }
}

#[test]
fn fields_of_later_milestones_are_valid() {
    let text = plus(
        "[tools.background]\nmemory_max = \"2GB\"\ncpu_quota = \"50%\"\n\
         [channels.slack]\nallow_from = [\"U0123\"]\ntoken_env = \"SLACK_TOKEN\"\nthreads = { reply = true }",
    );
    let def = parse(&with("version = 4", "")).unwrap();
    assert_eq!(def.version, Some(4));
    let def = parse(&text).unwrap();
    assert_eq!(def.tools.background.memory_max.bytes(), 2 << 30);
    assert_eq!(def.tools.background.cpu_quota.get(), 50);
    let slack = &def.channels.families["slack"];
    assert_eq!(slack.allow_from.as_deref(), Some(&["U0123".to_owned()][..]));
    assert_eq!(slack.settings["token_env"], "SLACK_TOKEN");
}

#[test]
fn thinking_is_kept_as_written() {
    let def = parse(&with("thinking = { type = \"enabled\", budget_tokens = 16000 }", "")).unwrap();
    assert_eq!(def.thinking, Some(serde_json::json!({"type": "enabled", "budget_tokens": 16000})));
}

#[test]
fn reasoning_is_a_level_left_out_by_default_and_kept_as_written() {
    assert_eq!(parse(M0).unwrap().reasoning, None);
    for (level, want) in [
        ("low", Reasoning::Low),
        ("medium", Reasoning::Medium),
        ("high", Reasoning::High),
        ("max", Reasoning::Max),
    ] {
        let def = parse(&with(&format!("reasoning = \"{level}\""), "")).unwrap();
        assert_eq!(def.reasoning, Some(want), "{level}");
        assert_eq!(serde_json::to_value(want).unwrap(), serde_json::json!(level));
    }
    // Every level is in the error's valid text.
    assert_eq!(Reasoning::valid(), "\"low\", \"medium\", \"high\", \"max\"");
}

#[test]
fn a_reasoning_level_that_is_not_one_is_an_error_that_lists_them() {
    let e = errors(&with("reasoning = \"extreme\"", ""));
    assert_eq!(
        e[0],
        "reasoning = \"extreme\": is not a reasoning level. Valid: \"low\", \"medium\", \
         \"high\", \"max\"."
    );
    for text in ["reasoning = 3", "reasoning = { level = \"high\" }"] {
        let e = errors(&with(text, ""));
        assert!(e[0].starts_with("reasoning = "), "{text}: {e:?}");
        assert!(e[0].contains("is not a reasoning level"), "{text}: {e:?}");
    }
}

#[test]
fn a_wrong_thinking_type_gives_more_than_one_shape_and_says_the_model_decides() {
    let e = errors(&with("thinking = \"on\"", ""));
    let line = &e[0];
    assert!(line.starts_with("thinking = \"on\": must be a table"), "{line}");
    assert!(line.contains("{ type = \"adaptive\" }"), "{line}");
    assert!(line.contains("{ type = \"enabled\", budget_tokens = 16000 }"), "{line}");
    assert!(line.contains("depends on the model"), "{line}");
    assert!(line.contains("or leave it out"), "{line}");
}

#[test]
fn hooks_parse_with_defaults_from_their_point() {
    let text = plus(
        r#"[[hooks.pre_step]]
name = "no-rm-rf"
cmd = ["/opt/daffy/hooks/no-rm-rf", "--strict"]
match = { tools = ["bash"] }

[[hooks.on_idle]]
name = "tests"
cmd = ["/opt/hooks/tests"]
timeout = "1m"
on_error = "continue"

[[hooks.on_start]]
name = "hello"
cmd = ["/opt/hooks/hello"]
"#,
    );
    let def = parse(&text).unwrap();
    let pre = &def.hooks.points[&HookPoint::PreStep][0];
    assert_eq!(pre.cmd, ["/opt/daffy/hooks/no-rm-rf", "--strict"]);
    assert_eq!(pre.matcher.tools.as_deref(), Some(&["bash".to_owned()][..]));
    assert_eq!(pre.timeout, Duration::from_secs(5));
    assert_eq!(pre.on_error.as_deref(), Some("block"));
    let idle = &def.hooks.points[&HookPoint::OnIdle][0];
    assert_eq!(
        (idle.timeout, idle.on_error.as_deref()),
        (Duration::from_mins(1), Some("continue"))
    );
    assert_eq!(def.hooks.points[&HookPoint::OnStart][0].on_error, None);
}

#[test]
fn bad_hooks_are_errors() {
    let text = plus(
        r#"[[hooks.pre_step]]
name = "a"
cmd = []
on_error = "continue"
match = { step = ["model"] }

[[hooks.pre_step]]
name = "a"
cmd = ["/x"]
match = { steps = ["fork"] }

[[hooks.on_stop]]
cmd = ["/y"]
on_error = "allow"
"#,
    );
    let e = errors(&text);
    let want = [
        "hooks.pre_step[0].match.step = [\"model\"]: unknown field. Valid: hooks.pre_step[0].match.steps.",
        "hooks.pre_step[0].cmd = []: must name an executable",
        "hooks.pre_step[0].on_error = \"continue\": is not a verdict of this point. Valid: allow, block.",
        "hooks.pre_step[1].match.steps = \"fork\": is not a step kind. Valid: model, tool.",
        "hooks.pre_step[1].name = \"a\": is not unique in this point",
        "hooks.on_stop[0].name: is required and not set",
        "hooks.on_stop[0].on_error = \"allow\": is not a verdict of this point. Valid: no on_error",
    ];
    for w in want {
        assert!(e.iter().any(|l| l.starts_with(w)), "want {w:?}, got {e:#?}");
    }
}

#[test]
fn version_is_the_short_sha256_of_the_text() {
    let v = version(M0);
    assert_eq!(v.len(), "sha256:".len() + 12);
    assert!(Hash::of(M0.as_bytes()).as_str().starts_with(&v));
    assert_eq!(version(M0), v);
    assert_ne!(version(&format!("{M0} ")), v);
}

#[test]
fn a_text_with_fleetds_number_has_it_in_its_version() {
    let text = format!("version = 4\n{M0}");
    let short = format!("sha256:{}", &Hash::of(text.as_bytes()).hex()[..12]);
    assert_eq!(version(&text), format!("v4 ({short})"));
    assert_eq!(number(&text), Some(4));
    assert_eq!(number(M0), None);
    assert_eq!(number("version = -1"), None);
    assert_eq!(number("version = \"4\""), None);
    assert_eq!(number("not toml ="), None);
}

#[test]
fn diff_names_the_changed_fields() {
    let old = parse(M0).unwrap();
    let new = parse(
        &M0.replace("claude-opus-5.5", "claude-sonnet-5")
            .replace("[operator]", "[tools.bash]\ntimeout = \"1m\"\n[[hooks.on_start]]\nname = \"h\"\ncmd = [\"/h\"]\n[channels.slack]\nallow_from = [\"U1\"]\n[operator]"),
    )
    .unwrap();
    assert_eq!(
        diff(&old, &new),
        ["channels.slack.allow_from", "hooks.on_start", "model", "tools.bash.timeout"]
    );
    assert_eq!(diff(&new, &old), diff(&old, &new));
    assert_eq!(diff(&old, &old), Vec::<String>::new());
}

#[test]
fn every_field_is_a_field_of_the_definition() {
    let def =
        parse(&plus("[compaction]\nprompt = \"p\"\n[limits]\nturn_steps = 50\ndaily_cost = \"5\"\n[children]\nmodels = [\"m\"]\n[context]\njs = \"return 1\""))
            .unwrap();
    let operator = Operator { slack: Some("U0123".into()), ..def.operator.clone() };
    let def = Definition {
        thinking: Some(serde_json::json!({})),
        reasoning: Some(Reasoning::High),
        version: Some(1),
        operator,
        ..def
    };
    let names = schema::leaves(&def);
    for f in field_names().iter().filter(|f| !f.contains('<')) {
        assert!(names.contains_key(*f), "{f} is not in Definition");
    }
}

#[test]
fn errors_convert_to_an_invalid_core_error_with_every_line() {
    let err: crate::Error = parse("name = 1\n").unwrap_err().into();
    assert_eq!(err.code(), "invalid");
    assert!(err.to_string().contains("\nname = 1: must be a string. Valid: \"pm\"."), "{err}");
    assert!(err.hint().is_some());
}

#[test]
fn budget_resume_is_operator_or_auto() {
    assert_eq!(parse(M0).unwrap().limits.budget_resume, "operator");
    let def = parse(&plus("[limits]\nbudget_resume = \"auto\"")).unwrap();
    assert_eq!(def.limits.budget_resume, "auto");
    let errs = parse(&plus("[limits]\nbudget_resume = \"later\"")).unwrap_err();
    assert!(errs.iter().any(|e| e.field == "limits.budget_resume"), "{errs:?}");
}

#[test]
fn operator_slack_is_a_user_id_and_required_with_slack() {
    let def = parse(&plus("slack = \"U0123\"")).unwrap();
    assert_eq!(def.operator.slack.as_deref(), Some("U0123"));
    let errs = parse(&plus("slack = \"operator\"")).unwrap_err();
    assert!(errs.iter().any(|e| e.field == "operator.slack"), "{errs:?}");
    let slack_on = plus("[channels]\nenabled = [\"cli\", \"slack\"]");
    let errs = parse(&slack_on).unwrap_err();
    assert!(errs.iter().any(|e| e.field == "operator.slack"), "{errs:?}");
}

#[test]
fn require_view_is_a_bool_or_one_of_three_names() {
    let mode = |v: &str| {
        let toml = plus(&format!("[files]\nrequire_view = {v}"));
        parse(&toml).unwrap().files.require_view
    };
    assert_eq!(parse(M0).unwrap().files.require_view, RequireView::Always);
    assert_eq!(mode("true"), RequireView::Always);
    assert_eq!(mode("\"always\""), RequireView::Always);
    assert_eq!(mode("\"stale\""), RequireView::Stale);
    assert_eq!(mode("\"off\""), RequireView::Off);
    assert_eq!(mode("false"), RequireView::Off);
    let e = errors(&plus("[files]\nrequire_view = \"sometimes\""));
    assert_eq!(
        e,
        ["files.require_view = \"sometimes\": is not a setting. Valid: \"always\", \"stale\", \
          \"off\", or true, false."]
    );
    let e = errors(&plus("[files]\nrequire_view = 1"));
    assert!(e.iter().any(|l| l.starts_with("files.require_view = 1: is not a setting")), "{e:?}");
}

#[test]
fn web_channel_defaults_to_64kb_and_operator_and_agents() {
    let def = parse(M0).unwrap();
    assert_eq!(def.channels.web.max_text.bytes(), 64 * 1024);
    assert_eq!(def.channels.web.allow_from, ["operator", "agents"]);
    let extra = "[channels.web]\nmax_text = \"1MB\"\nallow_from = [\"operator\", \"ci\"]";
    let set = parse(&plus(extra)).unwrap();
    assert_eq!(set.channels.web.max_text.bytes(), 1024 * 1024);
    assert_eq!(set.channels.web.allow_from, ["operator", "ci"]);
    let e = errors(&plus("[channels.web]\nmax_text = \"5\""));
    assert!(e.iter().any(|l| l.starts_with("channels.web.max_text = \"5\":")), "{e:?}");
    let e = errors(&plus("[channels.web]\nallow_from = \"ci\""));
    assert!(e.iter().any(|l| l.starts_with("channels.web.allow_from = \"ci\":")), "{e:?}");
}

#[test]
fn slack_allow_from_defaults_to_the_operator_and_agents() {
    let def = parse(&plus("slack = \"U0123\"")).unwrap();
    let slack = &def.channels.families["slack"];
    assert_eq!(slack.allow_from.as_deref(), Some(&["U0123".to_owned(), "agents".to_owned()][..]));
    let set = parse(&plus("slack = \"U0123\"\n[channels.slack]\nallow_from = [\"U9\"]")).unwrap();
    assert_eq!(set.channels.families["slack"].allow_from.as_deref(), Some(&["U9".to_owned()][..]));
    assert!(!parse(M0).unwrap().channels.families.contains_key("slack"));
}
