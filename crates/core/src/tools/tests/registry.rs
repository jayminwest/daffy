//! Registry, tools array, permit and validate.

use serde_json::{Value, json};

use super::{Fixture, at, hhmm, tools_config};
use crate::Error;
use crate::children::Kind::{Agent, Subagent, Subsession};
use crate::tools::{
    EffectPolicy, Enabled, Output, Refusal, Registry, StepCtx, Tool, ToolDef, ToolError, ToolUser,
};

fn registry() -> Registry {
    Registry::builtin(&tools_config(""), ToolUser::Agentd, None)
}

struct Named(&'static str);

impl Tool for Named {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: self.0.into(),
            description: "test".into(),
            input_schema: json!({"type": "object"}),
            policy: EffectPolicy::Rerun,
            background: false,
        }
    }

    fn run(&self, _input: &Value, _ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        Ok(Output::text("ran"))
    }
}

#[test]
fn registry_is_sorted_by_name_and_each_tool_has_a_fixed_policy() {
    let r = registry();
    assert_eq!(r.names(), ["bash", "edit", "read", "write"]);
    let policies: Vec<(String, EffectPolicy, bool)> =
        r.defs().into_iter().map(|d| (d.name, d.policy, d.background)).collect();
    assert_eq!(
        policies,
        [
            ("bash".into(), EffectPolicy::Surface, true),
            ("edit".into(), EffectPolicy::Verify, false),
            ("read".into(), EffectPolicy::Rerun, false),
            ("write".into(), EffectPolicy::Rerun, false),
        ]
    );
    assert_eq!(serde_json::to_string(&EffectPolicy::Verify).unwrap(), "\"verify\"");
}

#[test]
fn later_tools_join_in_name_order_and_names_stay_unique() {
    let mut r = registry();
    r.add(Box::new(Named("send"))).unwrap();
    r.add(Box::new(Named("cancel_timer"))).unwrap();
    assert_eq!(r.names(), ["bash", "cancel_timer", "edit", "read", "send", "write"]);
    let dup = r.add(Box::new(Named("send"))).unwrap_err();
    assert!(matches!(dup, Error::Conflict { .. }), "{dup}");
    let bad = r.add(Box::new(Named("Send-2"))).unwrap_err();
    assert!(matches!(bad, Error::Invalid { .. }), "{bad}");
    assert!(r.add(Box::new(Named(""))).is_err());
    assert_eq!(Registry::empty().names(), Vec::<&str>::new());
}

#[test]
fn array_is_the_provider_tool_json_in_a_fixed_order() {
    let r = registry();
    let bytes = r.array();
    assert_eq!(bytes, r.array(), "same bytes every time");
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.starts_with(r#"[{"name":"bash","description":"#), "{text}");
    assert_eq!(text.matches(r#"","input_schema":{"#).count(), 4, "{text}");
    assert_eq!(text.matches(r#"},{"name":""#).count(), 3, "{text}");
    let parsed: Vec<Value> = serde_json::from_str(&text).unwrap();
    assert!(parsed.iter().all(|t| t.as_object().unwrap().len() == 3));
    assert_eq!(serde_json::to_vec(&parsed).unwrap().len(), text.len(), "no whitespace");
}

#[test]
fn a_change_to_tools_enabled_does_not_change_the_tools_array() {
    let a = tools_config("[tools]\nenabled = [\"read\", \"edit\"]");
    let b = tools_config(
        "[tools]\nenabled = [\"read\"]\nworkdir = \"/x\"\n[tools.bash]\ntimeout = \"5s\"",
    );
    assert_ne!(a, b);
    assert_eq!(
        Registry::builtin(&a, ToolUser::Agentd, None).array(),
        Registry::builtin(&b, ToolUser::Agentd, None).array()
    );
}

#[test]
fn bash_disabled_at_14_00_is_revoked_at_14_05_and_runs_no_effect() {
    let fx = Fixture::new();
    let all = ["read", "write", "edit", "bash"];
    let enabled = Enabled::from_history(&[
        (at(9, 0), all.to_vec()),
        (at(14, 0), vec!["read", "write", "edit"]),
    ]);
    fx.clock.set(at(14, 5));
    let marker = fx.path("marker");
    let input = json!({"command": format!("touch {}", marker.display())});
    let got = registry().call("bash", &input, false, Agent, &enabled, &hhmm, &fx.ctx());
    assert_eq!(
        got,
        Err(Refusal::Revoked(
            "tool bash was disabled at 14:00. Enabled: edit, read, write.".into()
        ))
    );
    assert!(!marker.exists(), "no effect ran");
}

#[test]
fn a_tool_never_enabled_is_not_enabled() {
    let enabled = Enabled::new(["read", "edit", "read"]);
    assert_eq!(enabled.names(), ["edit", "read"]);
    assert_eq!(
        registry().permit("bash", false, Agent, &enabled, &hhmm),
        Err("tool bash is not enabled. Enabled: edit, read.".into())
    );
    assert_eq!(registry().permit("read", false, Agent, &enabled, &hhmm), Ok(()));
}

#[test]
fn disabled_at_is_the_latest_removal_and_a_re_enable_clears_it() {
    let history = [
        (at(1, 0), vec!["bash", "read"]),
        (at(2, 0), vec!["read"]),
        (at(3, 0), vec!["bash", "read"]),
        (at(4, 0), vec!["read"]),
    ];
    assert_eq!(Enabled::from_history(&history).disabled_at("bash"), Some(at(4, 0)));
    let back = Enabled::from_history(&history[..3]);
    assert_eq!(back.disabled_at("bash"), None);
    assert!(back.contains("bash"));
    assert_eq!(Enabled::from_history::<&str>(&[]), Enabled::default());
}

#[test]
fn a_fork_that_calls_bash_is_revoked_with_the_fork_text() {
    let r = registry();
    let enabled = Enabled::new(["bash", "read"]);
    assert_eq!(
        r.permit("bash", true, Agent, &enabled, &hhmm),
        Err("tool bash is not available during compaction. Use: read, write, edit, search.".into())
    );
    // The fork tools need no entry in tools.enabled; search does not exist yet.
    assert_eq!(r.permit("edit", true, Agent, &enabled, &hhmm), Ok(()));
    assert!(
        r.permit("search", true, Agent, &enabled, &hhmm).unwrap_err().contains("does not exist")
    );
}

#[test]
fn a_child_keeps_the_array_and_is_refused_what_its_kind_cannot_use() {
    let r = registry();
    let enabled = Enabled::new(["bash", "read"]);
    let permit = |name, kind| r.permit(name, false, kind, &enabled, &hhmm);
    for name in ["spawn_subsession", "set_timer", "send", "spawn_subagent"] {
        let err = permit(name, Subsession).unwrap_err();
        assert!(!err.contains("does not exist"), "{name}: {err}");
    }
    assert_eq!(
        permit("set_timer", Subsession),
        Err("tool set_timer is not available in a subsession: it ends with its task.".into())
    );
    assert!(permit("spawn_subagent", Subagent).unwrap_err().contains("only an agent starts"));
    // A subagent may spawn subsessions: the next check is the array's.
    assert!(permit("spawn_subsession", Subagent).unwrap_err().contains("does not exist"));
    assert!(permit("spawn_subagent", Agent).unwrap_err().contains("does not exist"));
    assert_eq!(permit("bash", Subsession), Ok(()));
    assert_eq!(permit("read", Subagent), Ok(()));
}

#[test]
fn an_unknown_tool_does_not_exist() {
    let r = registry();
    let enabled = Enabled::new(["nope"]);
    assert_eq!(
        r.permit("nope", false, Agent, &enabled, &hhmm),
        Err("tool nope does not exist. Tools: bash, edit, read, write.".into())
    );
    assert!(r.validate("nope", &json!({})).unwrap_err().contains("does not exist"));
}

#[test]
fn input_that_fails_the_schema_is_an_error_and_runs_no_effect() {
    let fx = Fixture::new();
    let enabled = Enabled::new(["write"]);
    let input = json!({"path": "a.txt", "content": 5});
    let got = registry().call("write", &input, false, Agent, &enabled, &hhmm, &fx.ctx());
    assert_eq!(got, Err(Refusal::Error("field content: expected string, got integer".into())));
    assert!(!fx.path("a.txt").exists(), "no effect ran");
    let ok = registry().call(
        "write",
        &json!({"path": "a.txt", "content": "x"}),
        false,
        Agent,
        &enabled,
        &hhmm,
        &fx.ctx(),
    );
    assert!(ok.is_ok(), "{ok:?}");
    let failed = registry().call(
        "read",
        &json!({"path": "missing"}),
        false,
        Agent,
        &Enabled::new(["read"]),
        &hhmm,
        &fx.ctx(),
    );
    assert!(matches!(failed, Err(Refusal::Error(t)) if t.contains("does not exist")));
}

#[test]
fn check_enabled_lists_the_tools_of_this_binary() {
    let r = registry();
    assert!(r.check_enabled(&["read", "bash"]).is_ok());
    let err = r.check_enabled(&["read", "shell"]).unwrap_err();
    assert_eq!(err.to_string(), "tools.enabled names unknown tools: shell");
    assert_eq!(err.hint(), Some("use tools of this binary: bash, edit, read, write"));
}

#[test]
fn lookups_find_a_tool_by_name() {
    assert_eq!(registry().def("read").unwrap().name, "read");
    assert!(registry().get("read").is_some());
}
