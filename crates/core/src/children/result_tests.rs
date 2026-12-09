//! `core/children.md`, "Result item" and "Lost": one item per subsession,
//! cut at `children.result_max` with the A22 marker, and `lost` for a
//! `subsession_started` with no item and no unit.

use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::context::tests::{Fx, def_text, parse};
use crate::hooks::{Hooks, Sink};
use crate::inbox::Inbox;
use crate::log::payloads::{ModelId, SubsessionStarted};
use crate::log::{EventKind, NewEvent, Outputs, Source};
use crate::{Seq, Timestamp};

fn outcome(end: End) -> Outcome {
    Outcome {
        end,
        started_at: Timestamp::from_millis(1_000),
        ended_at: Timestamp::from_millis(61_000),
        steps: 12,
        cost_micros: 3_400,
        worktree: Some("/data/sub/31/work".into()),
        model: "cheap".into(),
    }
}

#[test]
fn a_result_over_result_max_is_cut_with_the_marker_and_is_done() {
    let def = parse(&def_text("[children]\nresult_max = 10"));
    let bpt = u64::from(def.provider.bytes_per_token);
    let result = "word ".repeat(100);
    let item =
        result_item(Seq(31), &outcome(End::Done { result: result.clone(), step: Seq(77) }), &def);
    let total = 500u64.div_ceil(bpt);
    let shown = usize::try_from(10 * bpt).unwrap();
    assert_eq!(
        item.body,
        format!(
            "{}\n[cut: 10 of {total} tokens shown. Full result: step 77 of subsession 31's log.]",
            &result[..shown]
        )
    );
    assert_eq!(item.meta["status"], "done");
    assert_eq!(
        (item.source.to_string(), item.dedupe_key.as_str()),
        ("subsession:31".into(), "subsession:31")
    );
    let short =
        result_item(Seq(31), &outcome(End::Done { result: "ok".into(), step: Seq(77) }), &def);
    assert_eq!(short.body, "ok");
}

#[test]
fn the_meta_has_every_key_and_worktree_only_when_set() {
    let def = parse(&def_text(""));
    let item = result_item(Seq(31), &outcome(End::Lost { last_step: Some(Seq(40)) }), &def);
    assert_eq!(
        item.meta,
        json!({"step_id": 31, "status": "lost", "started_at": 1000, "ended_at": 61000,
               "steps": 12, "cost_micros": 3400, "worktree": "/data/sub/31/work", "model": "cheap"})
    );
    assert_eq!(item.sent_at, Timestamp::from_millis(61_000));
    let mut bare = outcome(End::Lost { last_step: None });
    bare.worktree = None;
    assert!(result_item(Seq(31), &bare, &def).meta.get("worktree").is_none());
}

#[test]
fn each_end_has_its_body() {
    let def = parse(&def_text(""));
    let body = |end| result_item(Seq(31), &outcome(end), &def).body;
    assert_eq!(
        body(End::Lost { last_step: Some(Seq(40)) }),
        "subsession 31 lost: its unit is gone and wrote no result. Its last committed step is 40 \
         of subsession 31's log. Read its log before you spawn it again."
    );
    assert_eq!(
        body(End::Failed { reason: "poison".into(), last_step: None }),
        "subsession 31 failed: poison. It committed no step."
    );
    assert_eq!(
        body(End::Ended { reason: "not needed".into(), last_step: Some(Seq(9)) }),
        "subsession 31 ended: not needed. Its last committed step is 9 of subsession 31's log."
    );
    assert_eq!(
        body(End::Done { result: " \n".into(), step: Seq(9) }),
        "subsession 31 is done. Its last message has no text."
    );
}

fn started(fx: &mut Fx, step_id: u64) {
    let s = SubsessionStarted {
        step_id: Seq(step_id),
        context: ChildContext::Fork,
        model: ModelId("m".into()),
        tools: vec!["read".into()],
        worktree: None,
        unit: format!("daffy-sub-{step_id}"),
    };
    fx.store.append(NewEvent::new(EventKind::SubsessionStarted(s))).unwrap();
}

#[test]
fn a_subsession_with_no_item_and_no_unit_is_lost_once() {
    let mut fx = Fx::new();
    let dir = tempfile::tempdir().unwrap();
    let mut inbox = Inbox::new(Outputs::new(dir.path()));
    inbox.open();
    let sink: Sink = Arc::new(|_: &str| {});
    let path = dir.path().to_owned();
    let hooks = Hooks::new(&fx.def.hooks, "pm", path.clone(), path, fx.clock.clone(), sink);
    for id in [5, 8, 11] {
        started(&mut fx, id);
    }
    assert_eq!(lost(&fx.store, &[Seq(8)]).unwrap(), [Seq(5), Seq(11)]);
    let item = result_item(Seq(5), &outcome(End::Lost { last_step: None }), &fx.def);
    assert_eq!(item.source, Source::new("subsession:5"));
    let first = inbox.receive(&mut fx.store, &fx.def, &hooks, item.clone()).unwrap();
    assert_eq!(inbox.receive(&mut fx.store, &fx.def, &hooks, item).unwrap(), first, "one item");
    assert_eq!(lost(&fx.store, &[Seq(8)]).unwrap(), [Seq(11)]);
    assert_eq!(lost(&fx.store, &[Seq(8), Seq(11)]).unwrap(), [] as [Seq; 0]);
}
