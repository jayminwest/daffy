//! A child's replica (`core/children.md`, "Logs"; M7): a push from
//! `<agent>/<name>` or `<agent>/[<name>/]sub-<id>` names that path and its
//! parent, or fleetd refuses it as `wrong_agent`.

use std::sync::Arc;

use super::*;
use crate::log::payloads::{AgentResumed, PauseBy};
use crate::log::{EventKind, NewEvent, Store};
use crate::{Clock, FakeClock};

fn refused<T: std::fmt::Debug>(r: Result<T, AcceptError>) -> Reject {
    match r {
        Err(AcceptError::Refused(r)) => r.error,
        other => panic!("want a refusal, got {other:?}"),
    }
}

/// The first push of a log named `name` whose row has `parent`.
fn push(name: &str, parent: Option<&str>) -> Push {
    let c: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("log.db");
    let mut log = match parent {
        Some(p) => Store::create_child(&file, name, p, c).unwrap(),
        None => Store::create(&file, name, c).unwrap(),
    };
    let e = EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator });
    log.append(NewEvent::new(e)).unwrap();
    batch(&log, &After::start(), u64::MAX).unwrap()
}

#[test]
fn a_child_pushes_under_its_path_with_its_parent() {
    let dir = tempfile::tempdir().unwrap();
    for (path, parent) in [("pm/lead", "pm"), ("pm/sub-3", "pm"), ("pm/lead/sub-2", "pm/lead")] {
        let push = push(path, Some(parent));
        assert_eq!(push.agent.parent.as_deref(), Some(parent));
        Replica::check_new(path, &push).unwrap();
        let file = file(dir.path(), path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut replica = Replica::create(&file, 1, Arc::new(FakeClock::default())).unwrap();
        assert_eq!(replica.accept(path, &push).unwrap().replicated_seq, crate::Seq(1), "{path}");
    }
}

#[test]
fn a_push_whose_parent_is_not_its_paths_is_wrong_agent() {
    // No parent, another parent, a parent on a root agent, another path.
    for (caller, name, parent) in [
        ("pm/lead", "pm/lead", None),
        ("pm/lead", "pm/lead", Some("qa")),
        ("pm/sub-3", "pm/sub-3", Some("pm/lead")),
        ("pm", "pm", Some("qa")),
        ("pm/lead", "pm/other", Some("pm")),
    ] {
        let push = push(name, parent);
        assert_eq!(refused(Replica::check_new(caller, &push)), Reject::WrongAgent, "{name}");
    }
    // A root agent's push names no parent, so an older agentd's push is unchanged.
    let root = push("qa", None);
    assert!(!serde_json::to_string(&root).unwrap().contains("parent"));
}
