//! `agents/pm.toml`, the definition of `daffy-pm` (`spec/agents/pm.md`,
//! "Tests"): it parses, invariant 1 holds, and it can split work into
//! subsessions.

use std::path::Path;

use daffy_core::channels::Address;
use daffy_core::definition::{self, Definition, FieldError};
use daffy_core::units::Usd;

/// The parsed file, or what is wrong with it.
fn pm() -> Result<Definition, String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../agents/pm.toml");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    definition::parse(&text).map_err(|errors: Vec<FieldError>| {
        let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
        format!("{}:\n{}", path.display(), lines.join("\n"))
    })
}

#[test]
fn the_pm_definition_parses_with_the_decided_values() {
    let def = pm().unwrap();
    assert_eq!(def.name, "daffy-pm");
    assert_eq!(def.model, "google/gemini-4-neon", "D12");
    assert_eq!(def.provider.upstream, "google-vertex/global", "D12");
    assert_eq!(def.limits.daily_cost, Some(Usd::parse("50").unwrap()), "D9");
    assert_eq!(def.channels.enabled, ["cli", "web"]);
    for rule in ["repeat = \"1d\"", "reason = \"nightly check\"", "22:00", "agent/daffy-pm/"] {
        assert!(def.identity.contains(rule), "the identity lacks {rule:?}");
    }
}

#[test]
fn the_operator_address_is_a_web_chat_dm_to_daffy_pm() {
    let def = pm().unwrap();
    assert!(def.operator.slack.is_none(), "operator.slack is removed in web-chat cutover");
    let address = def.operator.address.expect("operator.address is set");
    let address = Address::parse(&address).unwrap();
    assert_eq!(address.family(), "chat");
    assert_eq!(address.detail(), Some(format!("dm/{}", def.name).as_str()), "pl-112b69");
    assert_eq!(address.thread(), None);
    assert_eq!(def.channels.web.allow_from, ["operator", "agents"]);
}

// spec/agents/pm.md "Children"; spec/milestones.md M7 done-when 9.
#[test]
fn the_pm_can_split_work_into_3_subsessions_with_worktrees_of_its_clone() {
    let def = pm().unwrap();
    for tool in ["spawn_subsession", "spawn_subagent", "end_child", "list_children"] {
        assert!(def.tools.enabled.iter().any(|t| t == tool), "tools.enabled lacks {tool}");
    }
    assert!(def.children.max_subsessions >= 3, "3 subsessions at once (A21)");
    assert!(def.children.worktree, "a subsession gets a worktree by default (A12)");
    let workdir = def.tools.workdir.to_str().unwrap();
    assert!(
        def.identity.contains(&format!("The clone is at {workdir}.")),
        "tools.workdir {workdir} is not the clone that the identity names: a worktree needs a git repository"
    );
    assert!(def.child_models().contains(&def.model), "a fresh subsession can use the PM's model");
    assert!(
        def.identity.contains("Your only task:"),
        "a child's task is self-contained (daffy-825f)"
    );
}

/// A subagent's definition as the identity tells the PM to write one: no
/// caps of its own, so their defaults must be within the PM's (daffy-dfc6).
#[test]
fn a_subagent_written_as_the_identity_says_is_within_the_pm() {
    let def = pm().unwrap();
    let child = definition::parse(
        r#"
name = "daffy-pm/lead"
identity = "You lead a milestone."
model = "anthropic/claude-haiku-4.5"
provider.upstream = "amazon-bedrock"
channels.enabled = ["parent"]
operator.address = "parent"
tools.enabled = ["read", "bash", "send", "spawn_subsession"]
limits.daily_cost = "5"
"#,
    )
    .unwrap_or_else(|e| panic!("{}", definition::render(&e)));
    if let Err(errors) = daffy_core::children::subset(&def, &child) {
        let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
        panic!("not within daffy-pm:\n{}", lines.join("\n"));
    }
}
