//! `core/children.md`, "Subset" (A9, A21, A23): a child definition beyond
//! its parent's is refused with each field, the child's value and the
//! parent's.

use super::*;
use crate::children::subset::over;
use crate::definition::{self, Definition, Reasoning};

fn parse(text: &str) -> Definition {
    definition::parse(text).unwrap_or_else(|e| panic!("{}", definition::render(&e)))
}

fn parent() -> Definition {
    parse(
        r#"
name = "pm"
identity = "You plan."
model = "m"
[provider]
upstream = "anthropic"
[operator]
address = "cli"
[tools]
enabled = ["read", "write", "bash", "send", "set_timer", "codemode", "spawn_subsession"]
[limits]
daily_cost = "10"
turn_steps = 50
[children]
models = ["m", "cheap"]
"#,
    )
}

fn child(extra: &str) -> Definition {
    parse(&child_text(extra))
}

fn child_text(extra: &str) -> String {
    format!(
        r#"
name = "pm/lead"
identity = "You lead."
model = "cheap"
[provider]
upstream = "anthropic"
[operator]
address = "parent"
[channels]
enabled = ["parent"]
{extra}
"#
    )
}

const WITHIN: &str = r#"
[tools]
enabled = ["read", "bash"]
[limits]
daily_cost = "2.50"
turn_steps = 20
"#;

#[test]
fn a_child_within_its_parent_passes() {
    subset(&parent(), &child(WITHIN)).unwrap();
}

#[test]
fn each_field_beyond_the_parent_is_one_error_with_both_values() {
    let mut bad = child(
        r#"
[tools]
enabled = ["read", "spawn_subagent"]
[limits]
poison = 9
fleetd_wait = "1h"
tool_output_bytes = "1MB"
[children]
max_subsessions = 8
models = ["cheap", "big"]
"#,
    );
    bad.name = "ops/lead".into();
    bad.model = "big".into();
    bad.operator.address = Some("cli".into());
    bad.channels.enabled = vec!["cli".into(), "parent".into()];
    let errors = subset(&parent(), &bad).unwrap_err();
    let fields: Vec<&str> = errors.iter().map(|e| e.field.as_str()).collect();
    assert_eq!(
        fields,
        [
            "name",
            "tools.enabled",
            "model",
            "limits.daily_cost",
            "limits.tool_output_bytes",
            "limits.poison",
            "limits.fleetd_wait",
            "limits.turn_steps",
            "children.max_subsessions",
            "children.models",
            "channels.enabled",
            "operator.address",
        ]
    );
    let line = |f: &str| errors.iter().find(|e| e.field == f).unwrap().to_string();
    assert_eq!(
        line("tools.enabled"),
        "tools.enabled = [\"read\", \"spawn_subagent\"]: has spawn_subagent that the parent's \
         does not. Valid: a subset of [\"read\", \"write\", \"bash\", \"send\", \"set_timer\", \
         \"codemode\", \"spawn_subsession\"] (the parent's)."
    );
    assert_eq!(
        line("limits.poison"),
        "limits.poison = 9: is over the parent's. Valid: 3 (the parent's) or less."
    );
    assert!(line("limits.fleetd_wait").contains("\"1h\""), "{}", line("limits.fleetd_wait"));
    assert!(line("limits.fleetd_wait").contains("\"10m\""), "{}", line("limits.fleetd_wait"));
    assert!(line("model").contains("[\"m\", \"cheap\"]"), "{}", line("model"));
    assert!(line("limits.daily_cost").contains("\"10.00\" (the parent's)"));
    assert!(line("limits.turn_steps").contains("no limit"));
    assert!(line("operator.address").contains("\"parent\""));
    assert_eq!(
        line("name"),
        "name = \"ops/lead\": is not a subagent of the parent's. Valid: \"pm/<name>\"."
    );
}

#[test]
fn a_subagent_definition_named_like_a_subsession_names_name() {
    for (name, problem) in [
        ("pm/sub-1", "sub- marks a subsession's path"),
        ("pm/lead/sub-1", "one / after the parent's name"),
        ("pm/", "one / after the parent's name"),
    ] {
        let text = child_text(WITHIN).replace("\"pm/lead\"", &format!("{name:?}"));
        let errors = definition::parse(&text).unwrap_err();
        assert_eq!(errors.len(), 1, "{name}: {errors:?}");
        assert_eq!(errors[0].field, "name");
        assert!(errors[0].to_string().contains(problem), "{name}: {}", errors[0]);
    }
}

#[test]
fn a_budget_must_be_set_and_at_most_the_parents() {
    let over = child("[tools]\nenabled = []\n[limits]\ndaily_cost = \"11\"\nturn_steps = 5");
    let errors = subset(&parent(), &over).unwrap_err();
    assert_eq!(errors.len(), 1);
    assert_eq!(
        errors[0].to_string(),
        "limits.daily_cost = \"11.00\": is over the parent's. Valid: \"10.00\" (the parent's) or less."
    );
    // A parent with no budget still gives its child one.
    let mut free = parent();
    free.limits.daily_cost = None;
    free.limits.turn_steps = None;
    let errors = subset(&free, &child("[tools]\nenabled = [\"read\"]")).unwrap_err();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].to_string().contains("must be set"), "{}", errors[0]);
}

#[test]
fn a_child_resumes_by_itself_only_if_its_parent_does() {
    let p = parent();
    assert_eq!(p.limits.budget_resume, "operator", "the default");
    let auto = child(
        "[tools]\nenabled = [\"read\"]\n[limits]\ndaily_cost = \"2.50\"\nturn_steps = 20\nbudget_resume = \"auto\"",
    );
    let errors = subset(&p, &auto).unwrap_err();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(
        errors[0].to_string(),
        "limits.budget_resume = \"auto\": resumes by itself, and the parent's is \"operator\". \
         Valid: \"operator\" (the parent's)."
    );
    // "operator" is the default: a text that writes it, and one that leaves
    // it out, are within either parent's.
    subset(&p, &child(WITHIN)).unwrap();
    let mut quiet = parent();
    quiet.limits.budget_resume = "auto".into();
    subset(&quiet, &auto).unwrap();
    subset(&quiet, &child(WITHIN)).unwrap();
    // A mode is not an amount: nothing is written into the child's text.
    let written = over(&quiet, &auto);
    assert!(written.is_empty(), "{written:?}");
}

#[test]
fn a_parent_with_default_children_models_allows_only_its_own_model() {
    let mut p = parent();
    p.children.models = None;
    let mine = child(WITHIN);
    let errors = subset(&p, &mine).unwrap_err();
    let fields: Vec<&str> = errors.iter().map(|e| e.field.as_str()).collect();
    assert_eq!(fields, ["model"], "children.models left out is the child's model: no second error");
    let mut same = mine;
    same.model = "m".into();
    subset(&p, &same).unwrap();
}

#[test]
fn a_subsession_gets_the_parents_tools_without_those_it_cannot_use() {
    let p = parent();
    assert_eq!(tools_for(&p, None).unwrap(), ["read", "write", "bash", "codemode"]);
    let picked = ["read".to_owned(), "send".to_owned()];
    assert_eq!(tools_for(&p, Some(&picked)).unwrap(), picked);
    let err = tools_for(&p, Some(&["read".into(), "edit".into()])).unwrap_err();
    assert!(err.starts_with("tools edit are not in your tools.enabled. Pick from: read,"), "{err}");
}

#[test]
fn a_fork_keeps_the_parents_reasoning_level_and_fresh_takes_the_inputs_or_the_parents() {
    let mut p = parent();
    assert_eq!(reasoning_for(&p, ChildContext::Fork, None).unwrap(), None);
    assert_eq!(reasoning_for(&p, ChildContext::Fresh, None).unwrap(), None);
    let max = reasoning_for(&p, ChildContext::Fresh, Some(Reasoning::Max)).unwrap();
    assert_eq!(max, Some(Reasoning::Max));
    p.reasoning = Some(Reasoning::Low);
    assert_eq!(reasoning_for(&p, ChildContext::Fork, None).unwrap(), None);
    assert_eq!(reasoning_for(&p, ChildContext::Fresh, None).unwrap(), Some(Reasoning::Low));
    assert_eq!(
        reasoning_for(&p, ChildContext::Fresh, Some(Reasoning::High)).unwrap(),
        Some(Reasoning::High)
    );
    let err = reasoning_for(&p, ChildContext::Fork, Some(Reasoning::High)).unwrap_err();
    assert!(err.starts_with("a forked subsession keeps your reasoning level (low)"), "{err}");
    assert!(err.contains("use context fresh"), "{err}");
}

#[test]
fn a_fork_uses_the_parents_model_and_fresh_picks_from_children_models() {
    let p = parent();
    assert_eq!(model_for(&p, ChildContext::Fork, None).unwrap(), "m");
    let err = model_for(&p, ChildContext::Fork, Some("m")).unwrap_err();
    assert!(err.starts_with("a forked subsession uses your model m"), "{err}");
    assert_eq!(model_for(&p, ChildContext::Fresh, Some("cheap")).unwrap(), "cheap");
    assert_eq!(model_for(&p, ChildContext::Fresh, None).unwrap(), "m");
    let err = model_for(&p, ChildContext::Fresh, Some("big")).unwrap_err();
    assert_eq!(err, "model big is not in your children.models. Use one of: m, cheap.");
    let mut none = p;
    none.children.models = Some(Vec::new());
    let err = model_for(&none, ChildContext::Fresh, None).unwrap_err();
    assert!(err.contains("children.models is empty"), "{err}");
}
