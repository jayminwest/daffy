//! The Context page's reads against a real store.

use serde_json::json;

use super::*;
use crate::Clock as _;
use crate::context::tests::{Fx, def_text, parse, round};
use crate::log::payloads::InboxItem;
use crate::log::{Source, StepLink};

fn item(fx: &mut Fx, body: &str) -> Seq {
    let item = InboxItem {
        source: Source::new("cli"),
        sender: None,
        sent_at: fx.clock.now(),
        dedupe_key: body.into(),
        body: body.into(),
        meta: json!({}),
        ambient: false,
    };
    fx.append(EventKind::InboxReceived(item), StepLink::None)
}

#[test]
fn the_parts_are_the_bytes_build_gives_at_the_head_and_the_total_is_size() {
    let mut fx = Fx::new();
    fx.envelope("hello");
    round(&mut fx, 1);
    item(&mut fx, "next one");
    let v = context_view(&fx.store, &fx.def).unwrap();
    let req = fx.request();
    let names: Vec<&str> = v.parts.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["tools", "identity", "state", "handoff", "tail", "envelope"]);
    assert!(!v.function);
    assert_eq!(v.cache_ttl.as_deref(), Some(req.cache_ttl.as_str()));
    let text = |n: &str| v.parts.iter().find(|p| p.name == n).unwrap().text.clone();
    assert_eq!(text("tools"), req.tools.get());
    assert_eq!(text("identity"), req.system.identity());
    assert_eq!(text("state"), req.system.state());
    assert_eq!(text("handoff"), req.system.handoff());
    assert_eq!(text("tail"), serde_json::to_string(&req.messages).unwrap());
    assert_eq!(text("envelope"), "next one");
    let head = fx.store.head().unwrap();
    assert_eq!(v.tokens, crate::context::size(&fx.store, head, &fx.def).unwrap());
    let breaks: Vec<&str> =
        v.parts.iter().filter(|p| p.breakpoint).map(|p| p.name.as_str()).collect();
    assert_eq!(breaks, ["identity", "handoff", "tail"]);
    for p in &v.parts {
        assert_eq!(p.bytes, p.text.len() as u64);
        assert_eq!(p.tokens, estimate(p.bytes, &fx.def.provider));
    }
}

#[test]
fn a_context_functions_blocks_are_the_system_parts_with_their_breakpoints() {
    use crate::compaction::{self, Direct};
    use crate::context::tests::registry;
    for blocks in [vec!["all in one"], vec!["who", "rules", "now"]] {
        let mut fx = Fx::new();
        let mut p = compaction::prefix(&fx.def, "v2", &registry(&fx.def), None);
        p.system = Some(blocks.iter().map(|b| (*b).to_owned()).collect());
        let emergency = Direct::Emergency { handoff: "h".into() };
        compaction::run_direct(&mut fx.store, emergency, p, &mut std::io::sink()).unwrap();
        let v = context_view(&fx.store, &fx.def).unwrap();
        assert!(v.function);
        let system: Vec<(&str, &str, bool)> = v
            .parts
            .iter()
            .filter(|p| p.name.starts_with("system "))
            .map(|p| (p.name.as_str(), p.text.as_str(), p.breakpoint))
            .collect();
        let want: Vec<(String, &str, bool)> = blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (format!("system {}", i + 1), *b, i == 0 || i + 1 == blocks.len()))
            .collect();
        let want: Vec<(&str, &str, bool)> =
            want.iter().map(|(n, b, k)| (n.as_str(), *b, *k)).collect();
        assert_eq!(system, want);
        assert_eq!(v.parts.len(), blocks.len() + 3, "tools, the blocks, tail, envelope");
        let head = fx.store.head().unwrap();
        assert_eq!(v.tokens, crate::context::size(&fx.store, head, &fx.def).unwrap());
    }
}

#[test]
fn the_head_its_compaction_and_state_md_and_no_change_for_the_same_definition() {
    let fx = Fx::new();
    let v = context_view(&fx.store, &fx.def).unwrap();
    let start = v.start.clone().unwrap();
    assert_eq!(start.reason, "init");
    assert_eq!((v.failures, v.running, v.next.clone()), (0, None, vec![]));
    assert_eq!(v.prefix_version, Some(crate::definition::version(&def_text(""))));
    assert_eq!(v.compact_at, fx.def.compaction.compact_at);
    let state = v.state.unwrap();
    assert_eq!((state.size, state.limit), (0, fx.def.limits.state_bytes.bytes()));
    assert!(v.views.is_empty());
}

#[test]
fn next_compaction_names_each_prefix_input_the_definition_changes() {
    let fx = Fx::new();
    let text = def_text("").replace("\"m\"", "\"m2\"").replace("You plan.", "You review.");
    let v = context_view(&fx.store, &parse(&text)).unwrap();
    let inputs: Vec<&str> = v.next.iter().map(|n| n.input).collect();
    assert_eq!(inputs, ["model", "identity"]);
    assert_eq!((v.next[0].head.as_str(), v.next[0].next.as_str()), ("m", "m2"));
}

#[test]
fn a_reasoning_level_the_definition_sets_is_a_prefix_input_of_the_next_compaction() {
    let fx = Fx::new();
    let text = def_text("").replace("model = \"m\"", "model = \"m\"\nreasoning = \"high\"");
    let v = context_view(&fx.store, &parse(&text)).unwrap();
    let row = v.next.iter().find(|n| n.input == "reasoning").unwrap();
    assert_eq!((row.head.as_str(), row.next.as_str()), ("(none)", "high"));
}

#[test]
fn an_identity_change_shows_the_first_line_that_differs() {
    let line = |a: &str, b: &str| first_difference(a, b);
    let same = "You are pm.
Slack user ids: yours is U1";
    assert_eq!(
        line(
            same,
            "You are pm.
Slack user ids: yours is U2"
        )
        .0,
        "Slack user ids: yours is U1"
    );
    assert_eq!(
        line(
            "You are pm.",
            "You are pm.
more"
        ),
        ("(none)".into(), "more".into())
    );
    assert_eq!(
        line(
            "a
b", "c
b"
        ),
        ("a".into(), "c".into())
    );
}

#[test]
fn the_tail_is_its_blocks_newest_first_with_paging() {
    let mut fx = Fx::new();
    fx.envelope("hello there\nsecond line");
    round(&mut fx, 1);
    let blocks = tail(&fx.store, &fx.def, None, 10).unwrap();
    let kinds: Vec<&str> = blocks.iter().map(|b| b.block.as_str()).collect();
    assert_eq!(kinds, ["tool_result echo", "assistant", "envelope"]);
    assert_eq!(blocks[0].first_line, "out 1");
    assert_eq!(blocks[2].role, Role::User);
    assert!(blocks.iter().all(|b| b.tokens > 0));
    let older = tail(&fx.store, &fx.def, Some(blocks[0].seq), 1).unwrap();
    assert_eq!(older.iter().map(|b| b.seq).collect::<Vec<_>>(), [blocks[1].seq]);
}
