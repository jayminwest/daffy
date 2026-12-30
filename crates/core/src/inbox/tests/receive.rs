//! `receive`, `allow_from`, `wake_policy`, hooks, caps and system items.

use std::os::unix::fs::PermissionsExt as _;

use super::*;
use crate::hooks::Verdict;
use crate::inbox::{InboxError, pending, should_wake, text};
use crate::log::payloads::{AlertRaised, DefinitionLoaded, HookPoint, HookVerdict, WakeVerdict};

#[test]
fn given_an_item_with_a_dedupe_key_when_receive_gets_it_twice_then_one_inbox_received_and_the_same_seq()
 {
    let mut fx = Fx::new();
    let first = fx.receive(cli("k1", "hello")).unwrap();
    let again = fx.receive(cli("k1", "hello, retried")).unwrap();
    assert_eq!(first, again);
    assert_eq!(fx.count("inbox_received"), 1);
    assert_eq!(fx.count("wake_decided"), 1);
    // The same key from another source is another item.
    assert_ne!(fx.receive(item("dashboard:ops", "k1", "x")).unwrap(), first);
}

#[test]
fn given_a_definition_loaded_that_disables_a_tool_then_a_system_item_names_the_tool_in_the_same_transaction()
 {
    let mut fx = Fx::new();
    let old = fx.def.clone();
    let mut new = definition("[tools]\nenabled = [\"read\", \"write\", \"edit\"]");
    new.model = "m2".into();
    let body = text::definition_loaded("sha256:abc", &old, &new).unwrap();
    let (loaded, item) = fx
        .store
        .transaction(|tx| {
            let loaded =
                tx.append(NewEvent::new(EventKind::DefinitionLoaded(DefinitionLoaded {
                    version: "sha256:abc".into(),
                    text: String::new(),
                })))?;
            Ok((loaded, tx.receive_system(loaded, body)?))
        })
        .unwrap();
    let events = fx.events();
    let ts = |s: Seq| events.iter().find(|e| e.seq == s).unwrap().ts;
    assert_eq!((item, ts(item)), (loaded.next(), ts(loaded)));
    let got = fx.item(item);
    assert!(got.body.starts_with("definition changed to sha256:abc: "), "{}", got.body);
    assert!(got.body.contains("Tools enabled: none. Tools disabled: bash"), "{}", got.body);
    assert!(got.body.contains("model take effect at the next compaction."), "{}", got.body);
    assert_eq!(fx.verdict(item).verdict, WakeVerdict::Defer);
    assert_eq!(text::definition_loaded("v", &old, &old), None);
}

#[test]
fn a_changed_identity_and_channel_are_announced_and_only_identity_waits_for_compaction() {
    let old = definition("[channels.dashboard]\nallow_from = [\"U0123\"]");
    let mut new = definition("[channels.dashboard]\nallow_from = [\"U0999\"]");
    new.identity = "i2".into();
    let body = text::definition_loaded("v2", &old, &new).unwrap();
    assert!(body.contains("channels.dashboard.allow_from"), "{body}");
    assert!(body.ends_with(" identity take effect at the next compaction."), "{body}");
    assert!(!body.contains("Tools enabled"), "{body}");
}

#[test]
fn given_allow_from_u0123_and_an_item_from_u0999_then_the_item_and_drop_are_logged_and_never_delivered()
 {
    let mut fx = Fx::with("[channels.dashboard]\nallow_from = [\"U0123\"]");
    let mut bad = item("dashboard:ops", "s1", "hi");
    bad.sender = Some("U0999".into());
    let seq = fx.receive(bad).unwrap();
    let w = fx.verdict(seq);
    assert_eq!(w.verdict, WakeVerdict::Drop);
    assert_eq!(w.reason, "sender U0999 is not in channels.dashboard.allow_from");
    assert_eq!(fx.deliver(), None);
    assert!(!should_wake(&fx.store, None, crate::Timestamp(0)).unwrap());
    let mut good = item("dashboard:ops", "s2", "hi");
    good.sender = Some("U0123".into());
    let ok = fx.receive(good).unwrap();
    assert_eq!(fx.deliver_commit().unwrap().items, vec![ok]);
    // A dropped item stays in search.
    assert_eq!(fx.store.search("hi", 10).unwrap().len(), 2);
}

#[test]
fn allow_from_matches_the_id_part_of_a_sender_and_agents_matches_items_from_fleet_agents() {
    let mut fx = Fx::with("[channels.dashboard]\nallow_from = [\"U0123\", \"agents\"]");
    let from = |key: &str, sender: &str, meta: serde_json::Value| {
        let mut it = item("dashboard:ops/1.1", key, "hi");
        it.sender = Some(sender.into());
        it.meta = meta;
        it
    };
    let verdict = |fx: &mut Fx, it| {
        let seq = fx.receive(it).unwrap();
        fx.verdict(seq).verdict
    };
    let none = serde_json::json!({});
    assert_eq!(verdict(&mut fx, from("k1", "U0123 (Ada)", none.clone())), WakeVerdict::Wake);
    assert_eq!(verdict(&mut fx, from("k2", "U01 (U0123)", none.clone())), WakeVerdict::Drop);
    let agent = serde_json::json!({"agent": "agent-1"});
    assert_eq!(verdict(&mut fx, from("k3", "UA1 (agent-1)", agent)), WakeVerdict::Wake);
    // A person whose name is an agent's is not an agent.
    assert_eq!(verdict(&mut fx, from("k4", "UX (agent-1)", none)), WakeVerdict::Drop);
}

#[test]
fn web_allow_from_drops_a_sender_it_does_not_list_and_agents_matches_an_agent_item() {
    let mut fx = Fx::with("[channels.web]\nallow_from = [\"operator\", \"agents\"]");
    let from = |key: &str, sender: &str, meta: serde_json::Value| {
        let mut it = item("chat:dm/pm", key, "hi");
        it.sender = Some(sender.into());
        it.meta = meta;
        it
    };
    let verdict = |fx: &mut Fx, it| {
        let seq = fx.receive(it).unwrap();
        fx.verdict(seq).verdict
    };
    let operator = serde_json::json!({"sender_kind": "operator"});
    assert_eq!(verdict(&mut fx, from("k1", "operator", operator.clone())), WakeVerdict::Wake);
    let agent = serde_json::json!({"sender_kind": "agent"});
    assert_eq!(verdict(&mut fx, from("k2", "ci", agent)), WakeVerdict::Wake);
    let external = serde_json::json!({"sender_kind": "external"});
    let seq = fx.receive(from("k3", "app-1 (bot)", external)).unwrap();
    let w = fx.verdict(seq);
    let reason = "sender app-1 (bot) is not in channels.web.allow_from";
    assert_eq!((w.verdict, w.reason.as_str()), (WakeVerdict::Drop, reason));
}

#[test]
fn given_a_body_over_a_cap_then_the_body_is_cut_and_ends_with_the_marker_and_the_file_holds_the_full_body()
 {
    let mut fx = Fx::with("[limits]\ntool_output_lines = 3");
    let full = "a\nb\nc\nd\ne\n";
    let seq = fx.receive(cli("big", full)).unwrap();
    let stored = fx.item(seq).body;
    let path = Outputs::new(fx.dir.path()).item_path("big");
    assert_eq!(
        stored,
        format!("a\nb\nc\n[cut: showed 3 of 5 lines. Full output: {}]", path.display())
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), full);
}

#[test]
fn given_an_item_from_an_unknown_source_family_then_receive_errors_and_no_event_is_logged() {
    let mut fx = Fx::new();
    let before = fx.events().len();
    let err = fx.receive(item("email:ada", "e1", "x")).unwrap_err();
    assert!(matches!(err, InboxError::UnknownSource { .. }));
    assert_eq!(err.code(), "invalid");
    assert!(err.to_string().contains("cli, agent, slack"), "{err}");
    let err = fx.receive(cli("", "x")).unwrap_err();
    assert!(matches!(err, InboxError::NoDedupeKey { .. }), "{err}");
    let err = fx.receive(item("system", "system:1", "x")).unwrap_err();
    assert!(matches!(err, InboxError::SystemSource), "{err}");
    assert_eq!(fx.events().len(), before);
}

#[test]
fn given_an_item_from_source_system_then_the_agent_does_not_wake_and_a_cli_item_brings_both() {
    let mut fx = Fx::new();
    let alert = fx.store.raise(&AlertRaised::paused("x"), &mut Vec::new()).unwrap();
    let system = alert.next();
    assert_eq!(pending(&fx.store).unwrap(), vec![system]);
    assert!(!should_wake(&fx.store, None, crate::Timestamp(0)).unwrap());
    let cli = fx.receive(cli("c1", "hello")).unwrap();
    assert!(should_wake(&fx.store, None, crate::Timestamp(0)).unwrap());
    let d = fx.deliver_commit().unwrap();
    assert_eq!(d.items, vec![system, cli]);
    assert!(d.text.contains("agent paused by agentd: x."), "{}", d.text);
    assert_eq!(pending(&fx.store).unwrap(), Vec::<Seq>::new());
}

#[test]
fn given_an_on_idle_continue_then_the_agent_wakes_and_the_next_envelope_has_the_reason() {
    let mut fx = Fx::new();
    let verdict = HookVerdict {
        point: HookPoint::OnIdle,
        hook: "tests".into(),
        verdict: Verdict::Continue,
        reason: "tests fail".into(),
        error: None,
        duration_ms: 3,
        replaced_hash: None,
        js: None,
    };
    fx.store
        .transaction(|tx| {
            let v = tx.append(NewEvent::new(EventKind::HookVerdict(verdict)))?;
            tx.receive_system(v, text::hook_continue("tests", "tests fail"))
        })
        .unwrap();
    assert!(should_wake(&fx.store, None, crate::Timestamp(0)).unwrap());
    assert!(fx.deliver().unwrap().text.contains("\nhook tests: tests fail\n"));
}

/// Writes an executable `/bin/sh` script into the fixture dir. The hooks
/// run it as `/bin/sh <script>`: on macOS the first exec of a new
/// executable can take longer than a hook's timeout (daffy-9d2b84).
fn script(fx: &Fx, name: &str, body: &str) -> String {
    let path = fx.dir.path().join(name);
    std::fs::write(&path, format!("#!/bin/sh\ncat >/dev/null\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

/// One `[[hooks.on_receive]]` that runs `script` as `/bin/sh`, with a 60 s
/// timeout: under load (a parallel build, `check:coverage`) a spawn can take
/// seconds, and the 5 s default would kill a hook a test expects to answer
/// (daffy-12ca).
fn on_receive(name: &str, script: &str) -> String {
    format!(
        "[[hooks.on_receive]]\nname = \"{name}\"\ncmd = [\"/bin/sh\", \"{script}\"]\n\
         timeout = \"60s\"\n"
    )
}

#[test]
fn on_receive_hooks_replace_the_body_and_decide_the_verdict_in_the_items_transaction() {
    let mut fx = Fx::new();
    let cmd = script(&fx, "triage", r#"echo '{"verdict": "replace", "output": "[redacted]"}'"#);
    let later = script(&fx, "later", r#"echo '{"verdict": "defer", "reason": "not urgent"}'"#);
    fx.redefine(&[on_receive("triage", &cmd), on_receive("later", &later)].concat());
    let seq = fx.receive(cli("h1", "pw=hunter2")).unwrap();
    assert_eq!(fx.item(seq).body, "[redacted]");
    let w = fx.verdict(seq);
    assert_eq!((w.verdict, w.reason.as_str()), (WakeVerdict::Defer, "hook later: not urgent"));
    let kinds: Vec<&str> =
        fx.events().iter().skip_while(|e| e.seq < seq).map(|e| e.kind.name()).collect();
    assert_eq!(kinds, ["inbox_received", "hook_verdict", "hook_verdict", "wake_decided"]);
    assert!(!should_wake(&fx.store, None, crate::Timestamp(0)).unwrap());
}

#[test]
fn an_item_that_allow_from_drops_skips_the_hooks() {
    let mut fx = Fx::new();
    let cmd = script(&fx, "wake", r#"echo '{"verdict": "wake"}'"#);
    let hooks = on_receive("wake", &cmd);
    fx.redefine(&format!("[channels.dashboard]\nallow_from = [\"U1\"]\n{hooks}"));
    let seq = fx.receive(item("dashboard:x", "d1", "x")).unwrap();
    assert_eq!(fx.verdict(seq).verdict, WakeVerdict::Drop);
    assert_eq!(fx.count("hook_verdict"), 0);
}

#[test]
fn the_system_item_texts_follow_the_table() {
    let zone = crate::timefmt::Zone::utc();
    let at = FakeClock::START;
    assert_eq!(
        text::agentd_started(at, Duration::from_mins(130), 0, &zone),
        "agentd restarted at 2026-01-01 00:00 +00:00 after 2h 10m down."
    );
    assert_eq!(
        text::agentd_started(at, Duration::from_mins(5), 2, &zone),
        "agentd restarted at 2026-01-01 00:00 +00:00 after 5m down. 2 steps were in flight."
    );
    assert_eq!(text::max_tokens(8192), "your last response stopped at max_tokens (8192).");
}

#[test]
fn an_ambient_item_defers_and_ambient_wake_wakes_once_after_the_burst() {
    use crate::inbox::ambient_wake;
    let mut fx = Fx::new();
    let ambient =
        |key: &str| InboxItem { ambient: true, ..item("dashboard:ops/1.1", key, "update") };
    let start = fx.clock.now();
    let first = fx.receive(ambient("a1")).unwrap();
    assert_eq!(fx.verdict(first).verdict, WakeVerdict::Defer);
    // `off`: never wakes.
    assert!(!should_wake(&fx.store, None, Timestamp(i64::MAX)).unwrap());
    let ten = Some(Duration::from_secs(600));
    fx.clock.advance(Duration::from_secs(240));
    let second = fx.receive(ambient("a2")).unwrap();
    let due = Timestamp(start.as_millis() + 840_000);
    assert_eq!(ambient_wake(&fx.store, ten).unwrap(), Some(due));
    assert!(!should_wake(&fx.store, ten, Timestamp(due.as_millis() - 1)).unwrap());
    assert!(should_wake(&fx.store, ten, due).unwrap());
    assert_eq!(fx.deliver_commit().unwrap().items, vec![first, second]);
    assert_eq!(ambient_wake(&fx.store, ten).unwrap(), None);
}
