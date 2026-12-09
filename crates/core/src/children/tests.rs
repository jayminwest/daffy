//! `core/children.md`: paths (A10, A24) and permit in a child (A3).

use super::*;
use crate::Seq;
use crate::fleet::AgentName;

fn path(s: &str) -> ChildPath {
    ChildPath::parse(s).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn the_four_path_forms_parse_and_print_as_given() {
    for (s, kind) in [
        ("pm", Kind::Agent),
        ("pm/lead", Kind::Subagent),
        ("pm/sub-31", Kind::Subsession),
        ("pm/lead/sub-7", Kind::Subsession),
    ] {
        let p = path(s);
        assert_eq!((p.to_string().as_str(), p.kind()), (s, kind), "{s}");
        assert_eq!(Kind::of(s), kind, "{s}");
    }
    assert_eq!(Kind::of("not a path"), Kind::Agent);
    let p = path("pm/lead/sub-7");
    assert_eq!(
        (p.root().as_str(), p.subagent_name(), p.step_id()),
        ("pm", Some("lead"), Some(Seq(7)))
    );
}

#[test]
fn a_subsession_s_unit_names_its_subagent_and_its_step() {
    assert_eq!(path("pm/sub-31").unit().as_deref(), Some("daffy-sub-31"));
    assert_eq!(path("pm/lead/sub-7").unit().as_deref(), Some("daffy-sub-lead-7"));
    assert_eq!((path("pm").unit(), path("pm/lead").unit()), (None, None));
}

#[test]
fn a_path_outside_the_forms_is_refused_with_them() {
    for bad in [
        "",
        "PM",
        "pm/",
        "pm/Lead",
        "pm/sub-",
        "pm/sub-0",
        "pm/sub-07",
        "pm/sub-x",
        "pm/sub-1/lead",
        "pm/lead/x",
        "pm/a/b/c",
        "pm/lead/sub-1/sub-2",
    ] {
        let err = ChildPath::parse(bad).unwrap_err();
        assert_eq!(err.code(), "invalid", "{bad}");
        assert!(err.to_string().contains("<agent>/<name>/sub-<step_id>"), "{bad}: {err}");
    }
    let err = ChildPath::parse("pm/a/b/c").unwrap_err();
    assert!(err.to_string().contains("depth is at most three"), "{err}");
}

#[test]
fn a_subagent_name_is_lowercase_and_never_reads_as_a_subsession() {
    for ok in ["lead", "m7-lead", "3"] {
        check_name(ok).unwrap();
    }
    for bad in ["", "Lead", "a/b", "sub-1", "sub-lead", "a b", "stream", "events"] {
        let err = check_name(bad).unwrap_err();
        assert_eq!(err.code(), "invalid", "{bad}");
        assert!(err.to_string().contains("[a-z0-9-]+"), "{err}");
    }
}

#[test]
fn depth_is_at_most_three() {
    let pm = ChildPath::agent(AgentName::parse("pm").unwrap());
    let lead = pm.subagent("lead").unwrap();
    assert_eq!(lead.to_string(), "pm/lead");
    assert_eq!(lead.subsession(Seq(9)).unwrap().to_string(), "pm/lead/sub-9");
    assert_eq!(pm.subsession(Seq(4)).unwrap().to_string(), "pm/sub-4");
    let err = lead.subagent("x").unwrap_err();
    assert_eq!(err.code(), "refused");
    assert!(err.to_string().contains("only an agent starts subagents"), "{err}");
    let sub = pm.subsession(Seq(4)).unwrap();
    let err = sub.subsession(Seq(5)).unwrap_err();
    assert!(err.to_string().contains("a subsession starts nothing"), "{err}");
    assert!(sub.subagent("x").is_err());
    assert!(matches!(pm.subagent("sub-1"), Err(PathError::Name { .. })));
}

#[test]
fn a_path_is_within_its_ancestors_only() {
    let deep = path("pm/lead/sub-7");
    assert_eq!(deep.parent(), Some(path("pm/lead")));
    assert_eq!(path("pm/lead").parent(), Some(path("pm")));
    assert_eq!(path("pm/sub-3").parent(), Some(path("pm")));
    assert_eq!(path("pm").parent(), None);
    for ancestor in ["pm", "pm/lead", "pm/lead/sub-7"] {
        assert!(deep.is_within(&path(ancestor)), "{ancestor}");
    }
    for other in ["ops", "pm/other", "pm/sub-7", "pm/lead/sub-8"] {
        assert!(!deep.is_within(&path(other)), "{other}");
    }
    assert!(!path("pm").is_within(&path("pm/lead")));
}

#[test]
fn permit_refuses_what_a_child_cannot_use_with_the_table_text() {
    use Kind::{Subagent, Subsession};
    let refused = |k, t| permit_child(k, t).unwrap_err();
    assert_eq!(
        refused(Subsession, "spawn_subagent"),
        "tool spawn_subagent is not available in a subsession: only an agent starts subagents."
    );
    assert_eq!(
        refused(Subagent, "spawn_subagent"),
        "tool spawn_subagent is not available in a subagent: only an agent starts subagents."
    );
    for t in ["spawn_subsession", "end_child", "list_children"] {
        assert_eq!(
            refused(Subsession, t),
            format!("tool {t} is not available in a subsession: a subsession starts nothing.")
        );
        permit_child(Subagent, t).unwrap();
    }
    for t in ["set_timer", "cancel_timer"] {
        assert_eq!(
            refused(Subsession, t),
            format!("tool {t} is not available in a subsession: it ends with its task.")
        );
        permit_child(Subagent, t).unwrap();
    }
    assert_eq!(
        refused(Subsession, "send"),
        "a subsession reports through its result. End your turn with the result."
    );
    for t in ["send", "codemode", "read", "bash", "search"] {
        permit_child(Subagent, t).unwrap();
    }
    for t in ["codemode", "read", "write", "edit", "bash", "search", "list_timers"] {
        permit_child(Subsession, t).unwrap();
    }
    for t in ["spawn_subagent", "spawn_subsession", "send", "set_timer"] {
        permit_child(Kind::Agent, t).unwrap();
    }
}

#[test]
fn a_subagent_sends_to_parent_only_and_a_subsession_sends_nothing() {
    permit_send(Kind::Subagent, "parent").unwrap();
    permit_send(Kind::Agent, "cli").unwrap();
    assert_eq!(permit_send(Kind::Subagent, "cli").unwrap_err(), "send to parent only");
    assert_eq!(permit_send(Kind::Subagent, "slack:#daffy").unwrap_err(), "send to parent only");
    assert!(permit_send(Kind::Subsession, "parent").unwrap_err().contains("through its result"));
    assert_eq!(
        gateway_write("github.create_issue"),
        "tool github.create_issue writes. A subsession has gateway reads only: put the write in \
         your result, and your parent makes it."
    );
}
