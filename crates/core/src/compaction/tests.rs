//! Tests for the M0 part of `core/compaction.md`: `run_direct` and the prefix.

use std::io::sink;

use crate::context::tests::{Fx, def_text, parse, registry};
use crate::definition::Reasoning;
use crate::log::EventKind;
use crate::log::payloads::{ChangeCause, CompactionReason};
use crate::{Hash, Seq, definition, state};

use super::head::switched;
use super::{Direct, identity, prefix, run_direct};

fn completed(fx: &Fx) -> Vec<(Seq, EventKind)> {
    fx.store
        .read(..)
        .unwrap()
        .into_iter()
        .filter(|e| matches!(e.kind, EventKind::CompactionCompleted(_)))
        .map(|e| (e.seq, e.kind))
        .collect()
}

#[test]
fn init_writes_one_compaction_completed_with_reason_init_and_a_prefix() {
    let fx = Fx::new();
    let events = fx.store.read(..).unwrap();
    let started: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::CompactionStarted(s) => Some((e.seq, s.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(started.len(), 1);
    let (started_seq, s) = &started[0];
    assert_eq!(s.reason, CompactionReason::Init);
    assert_eq!(s.old_head, Seq(0));
    let all = completed(&fx);
    assert_eq!(all.len(), 1);
    let EventKind::CompactionCompleted(c) = &all[0].1 else { unreachable!() };
    assert_eq!((c.started, c.new_head), (*started_seq, *started_seq));
    assert_eq!(fx.store.head().unwrap(), *started_seq);
    assert_eq!(c.handoff, "");
    assert_eq!(c.fork_steps, 0);
    let text = def_text("");
    assert_eq!(c.prefix, prefix(&fx.def, &definition::version(&text), &registry(&fx.def), None));
    assert_eq!(c.prefix.cache_ttl, "1h");
    assert_eq!(state::last(fx.store.db()).unwrap(), Some(c.state_version));
}

#[test]
fn an_identity_change_reaches_the_prefix_only_at_the_next_compaction() {
    let mut fx = Fx::new();
    let before = fx.request();
    let text = def_text("").replace("You plan.", "You build.");
    let changed = parse(&text);
    assert_eq!(fx.request().system, before.system);
    let next = prefix(&changed, &definition::version(&text), &registry(&changed), None);
    run_direct(&mut fx.store, Direct::Emergency { handoff: "gone".into() }, next, &mut sink())
        .unwrap();
    let after = fx.request();
    assert!(after.system.identity().contains("You build."), "{}", after.system.identity());
    assert!(after.system.handoff().ends_with("\n\ngone"), "{}", after.system.handoff());
}

#[test]
fn a_reasoning_change_is_a_model_switch_and_the_request_sends_the_level() {
    let mut fx = Fx::new();
    let text = def_text("").replace("model = \"m\"", "model = \"m\"\nreasoning = \"high\"");
    let def = parse(&text);
    let old = prefix(&fx.def, "v1", &registry(&fx.def), None);
    let new = prefix(&def, "v2", &registry(&def), None);
    assert!(switched(&old, &new), "a level ties the context to another request");
    assert_eq!(fx.request().reasoning, None);
    run_direct(&mut fx.store, Direct::Emergency { handoff: "h".into() }, new, &mut sink())
        .unwrap();
    assert_eq!(fx.request().reasoning, Some(Reasoning::High));
}

#[test]
fn a_compaction_after_a_state_edit_snapshots_the_edit() {
    let mut fx = Fx::new();
    fx.store
        .transaction(|tx| {
            let s = state::changed(tx.db(), Hash::of(b"facts"), "facts".into(), ChangeCause::Step)?;
            tx.append(crate::log::NewEvent::new(EventKind::StateChanged(s)))
        })
        .unwrap();
    assert_eq!(fx.request().system.state(), crate::context::EMPTY_STATE);
    let p = prefix(&fx.def, "sha256:000000000000", &registry(&fx.def), None);
    let old_head = fx.store.head().unwrap();
    let head = run_direct(&mut fx.store, Direct::Emergency { handoff: "h".into() }, p, &mut sink())
        .unwrap();
    assert!(head > old_head);
    assert_eq!(fx.request().system.state(), "facts");
    let started = fx.store.read(head..=head).unwrap().pop().unwrap();
    let EventKind::CompactionStarted(s) = started.kind else { unreachable!() };
    assert_eq!((s.reason, s.old_head), (CompactionReason::Emergency, old_head));
    assert_eq!(s.model.0, "m");
}

#[test]
fn run_direct_before_state_init_names_the_fix() {
    let dir = tempfile::tempdir().unwrap();
    let clock = std::sync::Arc::new(crate::FakeClock::default());
    let mut store = crate::log::Store::create(&dir.path().join("a.db"), "pm", clock).unwrap();
    let def = parse(&def_text(""));
    let p = prefix(&def, "v", &registry(&def), None);
    let err = run_direct(&mut store, Direct::Init, p, &mut sink()).unwrap_err();
    assert!(err.to_string().contains("state::init"), "{err}");
    assert_eq!(store.read(..).unwrap().len(), 0);
}

#[test]
fn identity_lists_name_role_channels_operator_and_send_to() {
    let def = parse(&def_text(""));
    assert_eq!(
        identity(&def, Some("UBOT")),
        "You are the agent pm.\nRole: plans work\nChannels: cli\nOperator address: cli\n\
         You can send to: cli\n\nYou plan."
    );
}

#[test]
fn with_slack_identity_names_the_bots_and_the_operators_user_ids() {
    let def = parse(
        "name = \"pm\"\nidentity = \"You plan.\"\nmodel = \"m\"\n\
         [provider]\nupstream = \"anthropic\"\n[operator]\naddress = \"slack:@U0123\"\n\
         slack = \"U0123\"\n[channels]\nenabled = [\"slack\"]\nsend_to = [\"slack:#daffy\"]\n",
    );
    let head = "You are the agent pm.\nChannels: slack\nOperator address: slack:@U0123\n\
                You can send to: slack:#daffy\n";
    assert_eq!(
        identity(&def, Some("UBOT")),
        format!(
            "{head}Slack user ids: yours is UBOT, the operator's is U0123. \
             Mention a user as <@id>.\n\nYou plan."
        )
    );
    assert_eq!(
        identity(&def, None),
        format!(
            "{head}Slack user ids: the operator's is U0123. Mention a user as <@id>.\n\nYou plan."
        )
    );
}

// core/context.md, "Children in the identity text" (A18, A21, A22).
#[test]
fn with_a_spawn_tool_identity_has_choosing_a_kind_and_the_caps() {
    let plain = identity(&parse(&def_text("")), None);
    assert!(!plain.contains("Subsession"), "{plain}");
    for tool in ["spawn_subsession", "spawn_subagent"] {
        let def = parse(&def_text(&format!(
            "[tools]\nenabled = [\"read\", \"{tool}\"]\n[children]\nmax_subsessions = 2\n"
        )));
        let text = identity(&def, None);
        assert!(text.starts_with(&format!("{plain}\n\nChildren: ")), "{text}");
        for part in [
            "- Subsession: one bounded task that ends with a result.",
            "- Subagent: a responsibility that outlives one task",
            "- The test: must it remember anything after it reports?",
            "- Whether to delegate, and how much, is this definition's choice",
            "Caps: 2 subsessions run at once on this VM, at every depth \
             (children.max_subsessions); 3 subagents (children.max_subagents). You read at most \
             8000 tokens",
        ] {
            assert!(text.contains(part), "{part:?} not in {text}");
        }
        // The harness describes the kinds and the test; how much to delegate
        // is the definition's (daffy-b703ae).
        for push in ["Do it yourself", "Delegate the rest", "start few", "Start several"] {
            assert!(!text.contains(push), "{push:?} in {text}");
        }
    }
}
