//! The shared tests of `core/channels.md` and the router's own checks.

use std::path::Path;
use std::sync::Arc;

use serde_json::json;

use super::super::contract::{Fixture, Inbound};
use super::super::{ChannelError, Router, SendTool, add_tool};
use super::{Faults, Fx, definition};
use crate::inbox::text::definition_loaded;
use crate::log::payloads::InboxDelivered;
use crate::log::{EventKind, NewEvent};
use crate::tools::{self, PlainFiles, Registry, StepCtx, Tool, ToolUser};
use crate::{FakeClock, Seq, Timestamp};

fn router(fx: &Fx, extra: &[&Fx]) -> Router {
    let mut r = Router::new(fx.store.clone(), &fx.def).unwrap();
    r.add(fx.adapter.clone()).unwrap();
    for other in extra {
        r.add(other.adapter.clone()).unwrap();
    }
    r
}

/// Runs `send` as step `step_id`.
fn send(r: Router, to: &str, text: &str, step_id: u64) -> Result<String, String> {
    let clock = FakeClock::default();
    let ctx = StepCtx {
        step_id: Seq(step_id),
        attempt: 1,
        workdir: Path::new("."),
        clock: &clock,
        files: &PlainFiles,
    };
    let tool = SendTool(Arc::new(r));
    tool.run(&json!({"to": to, "text": text}), &ctx).map(|o| o.text).map_err(|e| e.0)
}

fn inbound(fx: &mut Fx, id: &str, thread: Option<&str>) {
    let m = Inbound {
        id: id.into(),
        sender: "S1".into(),
        text: "hi".into(),
        thread: thread.map(Into::into),
    };
    fx.inbound(&m, false).unwrap();
}

/// Marks every item delivered, as the loop does.
fn deliver_all(fx: &Fx) {
    let mut store = fx.store.lock().unwrap();
    let items: Vec<Seq> = store
        .read(..)
        .unwrap()
        .into_iter()
        .filter(|e| matches!(e.kind, EventKind::InboxReceived(_)))
        .map(|e| e.seq)
        .collect();
    let d = InboxDelivered { items, now: Timestamp(0), more: 0, text: String::new() };
    store.append(NewEvent::new(EventKind::InboxDelivered(d))).unwrap();
}

#[test]
fn operator_resolves_to_operator_address_and_the_output_shows_it() {
    let fx = Fx::new("cli", false, Faults::default(), "operator.address = \"cli\"");
    let out = send(router(&fx, &[]), "operator", "hello", 7).unwrap();
    assert_eq!(out, "sent to cli as p1");
    let posted = fx.posted();
    assert_eq!((posted.len(), posted[0].text.as_str()), (1, "hello"));
    assert_eq!(posted[0].key, "pm/1/7");
}

#[test]
fn no_operator_address_lists_the_enabled_families_and_recent_sources() {
    let mut fx = Fx::new("cli", false, Faults::default(), "");
    inbound(&mut fx, "m1", None);
    let e = send(router(&fx, &[]), "operator", "hello", 7).unwrap_err();
    assert_eq!(e, "no operator address. Send to one of: cli, cli:#c");
    assert_eq!(fx.sent_count(), 0);
}

#[test]
fn a_family_that_is_not_enabled_gives_error_and_no_adapter_runs() {
    let fx = Fx::new("cli", false, Faults::default(), "channels.send_to = [\"slack:#daffy\"]");
    let slack = Fx::slack(Faults::default());
    let e = send(router(&fx, &[&slack]), "slack:#daffy", "hello", 7).unwrap_err();
    assert_eq!(e, "channel slack is not enabled. Enabled: cli");
    assert_eq!((fx.sent_count(), slack.sent_count()), (0, 0));
}

#[test]
fn an_address_not_allowed_gives_error_with_the_allowed_addresses() {
    let extra = "channels.enabled = [\"slack\"]\nchannels.send_to = [\"slack:#daffy\"]\noperator.address = \"slack:@me\"";
    let fx = Fx::new("slack", true, Faults::default(), extra);
    let e = send(router(&fx, &[]), "slack:#other", "hello", 7).unwrap_err();
    assert_eq!(
        e,
        "slack:#other is not an allowed address. Allowed: operator, slack:#daffy. To allow it, the operator adds it to channels.send_to."
    );
    assert_eq!(fx.sent_count(), 0);
}

#[test]
fn delivered_sources_and_their_threads_are_allowed_but_pending_ones_are_not() {
    let mut fx = Fx::new("slack", true, Faults::default(), "channels.enabled = [\"slack\"]");
    inbound(&mut fx, "m1", None);
    let e = send(router(&fx, &[]), "slack:#c", "early", 7).unwrap_err();
    assert!(e.starts_with("slack:#c is not an allowed address. Allowed: operator."), "{e}");
    deliver_all(&fx);
    assert_eq!(send(router(&fx, &[]), "slack:#c", "a", 8).unwrap(), "sent to slack:#c as p1");
    assert_eq!(send(router(&fx, &[]), "slack:#c/9", "b", 9).unwrap(), "sent to slack:#c/9 as p2");
    assert_eq!(router(&fx, &[]).allowed().unwrap(), ["operator", "slack:#c"]);
}

#[test]
fn the_conversation_of_a_delivered_thread_is_allowed_for_a_top_level_post() {
    let mut fx = Fx::new("slack", true, Faults::default(), "channels.enabled = [\"slack\"]");
    inbound(&mut fx, "m1", Some("5.5"));
    deliver_all(&fx);
    let allowed = router(&fx, &[]).allowed().unwrap();
    assert_eq!(allowed, ["operator", "slack:#c/5.5", "slack:#c"]);
    assert_eq!(send(router(&fx, &[]), "slack:#c", "all", 8).unwrap(), "sent to slack:#c as p1");
}

#[test]
fn the_web_adapter_serves_chat_addresses() {
    let extra = "channels.enabled = [\"web\"]\nchannels.send_to = [\"chat:daffy\"]\n\
        operator.address = \"chat:dm/pm\"";
    let mut fx = Fx::new("web", true, Faults::default(), extra);
    assert_eq!(
        send(router(&fx, &[]), "chat:daffy", "hello", 7).unwrap(),
        "sent to chat:daffy as p1"
    );
    assert_eq!(
        send(router(&fx, &[]), "operator", "hello", 8).unwrap(),
        "sent to chat:dm/pm as p2"
    );
    let e = send(router(&fx, &[]), "chat:other", "hello", 9).unwrap_err();
    assert_eq!(
        e,
        "chat:other is not an allowed address. Allowed: operator, chat:daffy. \
         To allow it, the operator adds it to channels.send_to."
    );
    inbound(&mut fx, "m1", None);
    deliver_all(&fx);
    assert_eq!(router(&fx, &[]).allowed().unwrap(), ["operator", "chat:daffy", "chat:#c"]);
}

#[test]
fn the_operator_address_itself_is_allowed() {
    let fx = Fx::new("cli", false, Faults::default(), "operator.address = \"cli\"");
    assert_eq!(send(router(&fx, &[]), "cli", "hi", 7).unwrap(), "sent to cli as p1");
}

#[test]
fn a_bad_address_names_the_valid_forms() {
    let fx = Fx::new("cli", false, Faults::default(), "operator.address = \"cli\"");
    let e = send(router(&fx, &[]), "Slack #x", "hi", 7).unwrap_err();
    assert!(e.contains("is not an address. Use <family>"), "{e}");
}

#[test]
fn a_thread_on_a_family_with_no_threads_gives_the_adapters_error() {
    let mut fx = Fx::new("agent", false, Faults::default(), "channels.enabled = [\"agent\"]");
    inbound(&mut fx, "m1", None);
    deliver_all(&fx);
    let e = send(router(&fx, &[]), "agent:#c/4", "hi", 7).unwrap_err();
    assert_eq!(e, "agent:#c/4 has no threads. Send to agent:#c");
}

#[test]
fn enabling_a_channel_keeps_the_tools_array_and_gives_a_system_item() {
    let old = Fx::new("cli", false, Faults::default(), "operator.address = \"cli\"");
    let new = definition("operator.address = \"cli\"\nchannels.enabled = [\"cli\", \"slack\"]");
    let array = |def: &crate::definition::Definition| {
        let mut registry = Registry::builtin(&def.tools, ToolUser::Agentd, None);
        let r = Arc::new(Router::new(old.store.clone(), def).unwrap());
        add_tool(&mut registry, &r).unwrap();
        assert_eq!(registry.def("send").unwrap().policy, tools::EffectPolicy::Verify);
        registry.array()
    };
    assert_eq!(array(&old.def), array(&new));
    let text = definition_loaded("sha256:000000000000", &old.def, &new).unwrap();
    assert!(text.contains("channels.enabled"), "{text}");
}

#[test]
fn verify_maps_the_adapters_answer_and_cannot_tell_when_it_cannot_resolve() {
    let fx = Fx::new("cli", false, Faults::default(), "operator.address = \"cli\"");
    let tool = SendTool(Arc::new(router(&fx, &[])));
    let clock = FakeClock::default();
    let ctx = StepCtx {
        step_id: Seq(3),
        attempt: 2,
        workdir: Path::new("."),
        clock: &clock,
        files: &PlainFiles,
    };
    let input = json!({"to": "operator", "text": "x"});
    assert_eq!(tool.verify(&input, &ctx), tools::VerifyResult::NotHappened);
    tool.run(&input, &ctx).unwrap();
    let happened = tools::VerifyResult::Happened(tools::Output::text("sent to cli as p1"));
    assert_eq!(tool.verify(&input, &ctx), happened);
    let far = json!({"to": "slack:#x", "text": "x"});
    assert_eq!(tool.verify(&far, &ctx), tools::VerifyResult::CannotTell);
    assert_eq!(tool.verify(&json!({}), &ctx), tools::VerifyResult::CannotTell);
}

#[test]
fn startup_checks_and_start_all() {
    let fx = Fx::new("cli", false, Faults::default(), "");
    let mut r = router(&fx, &[]);
    let dup = r.add(fx.adapter.clone()).unwrap_err();
    assert_eq!(
        (dup.code(), dup.to_string().as_str()),
        ("conflict", "channel cli already has an adapter")
    );
    let slack = definition("channels.enabled = [\"cli\", \"slack\"]");
    let e = r.check_enabled(&slack).unwrap_err();
    assert_eq!(e.to_string(), "channel slack has no adapter in this binary. Adapters: cli");
    assert_eq!(e.code(), "config");
    r.check_enabled(&fx.def).unwrap();
    r.load(&slack);
    assert!(matches!(r.resolve("operator"), Err(ChannelError::NoOperator { .. })));
    let other = Fx::slack(Faults::default());
    r.add(other.adapter.clone()).unwrap();
    *other.adapter.inbox.lock().unwrap() = None;
    *fx.adapter.inbox.lock().unwrap() = None;
    r.start_all(&fx.handle(), &["cli"]).unwrap();
    assert!(other.adapter.inbox.lock().unwrap().is_some());
    assert!(fx.adapter.inbox.lock().unwrap().is_none());
}

#[test]
fn error_codes_are_stable() {
    let fx = Fx::new("cli", false, Faults::default(), "channels.send_to = [\"slack:#daffy\"]");
    let r = router(&fx, &[]);
    let code = |to: &str| r.resolve(to).err().map(|e| e.code());
    assert_eq!(code("x y"), Some("invalid"));
    assert_eq!(code("slack:#daffy"), Some("config"));
    assert_eq!(code("slack:#nope"), Some("not_allowed"));
    assert_eq!(code("operator"), Some("config"));
    let long = r.send("cli", "", Seq(1)).err().map(|e| e.code());
    assert_eq!(long, Some("not_allowed"));
}

#[test]
fn the_parent_link_needs_no_enabled_family_and_a_subagent_sends_to_parent_only() {
    use std::sync::Mutex;

    use crate::log::Store;
    use crate::log::payloads::SubagentStarted;
    let fx = Fx::new("cli", false, Faults::default(), "operator.address = \"cli\"");
    let link = Fx::new("subagent", false, Faults::default(), "");
    let s = SubagentStarted { name: "lead".into(), definition: "v1".into() };
    fx.store.lock().unwrap().append(NewEvent::new(EventKind::SubagentStarted(s))).unwrap();
    let r = router(&fx, &[&link]);
    assert!(r.allowed().unwrap().contains(&"subagent:lead".to_owned()));
    assert_eq!(send(r, "subagent:lead", "rebase", 7).unwrap(), "sent to subagent:lead as p1");
    let e = send(router(&fx, &[&link]), "subagent:ops", "x", 8).unwrap_err();
    assert!(e.starts_with("subagent:ops is not an allowed address"), "{e}");
    // In the subagent: `operator` is `parent`, and nothing else is reached.
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let child = Store::create_child(&dir.path().join("agent.db"), "pm/lead", "pm", clock).unwrap();
    let parent = Fx::new("parent", false, Faults::default(), "");
    let extra = "operator.address = \"parent\"\nchannels.send_to = [\"cli\"]";
    let mut r = Router::new(Arc::new(Mutex::new(child)), &definition(extra)).unwrap();
    r.add(parent.adapter.clone()).unwrap();
    r.add(fx.adapter.clone()).unwrap();
    let r = Arc::new(r);
    assert_eq!(r.resolve("operator").unwrap().1.to_string(), "parent");
    let e = r.resolve("cli").err().unwrap();
    assert_eq!((e.code(), e.to_string().as_str()), ("not_allowed", "send to parent only"));
}

/// Runs `send` with `files` as step `step_id`.
fn send_files(r: Router, to: &str, files: &[&Path], step_id: u64) -> Result<String, String> {
    let clock = FakeClock::default();
    let ctx = StepCtx {
        step_id: Seq(step_id),
        attempt: 1,
        workdir: Path::new("."),
        clock: &clock,
        files: &PlainFiles,
    };
    let files: Vec<String> = files.iter().map(|p| p.display().to_string()).collect();
    let input = json!({"to": to, "text": "look", "files": files});
    SendTool(Arc::new(r)).run(&input, &ctx).map(|o| o.text).map_err(|e| e.0)
}

#[test]
fn files_on_a_family_that_takes_none_give_error_and_no_adapter_call() {
    let fx = Fx::new("cli", false, Faults::default(), "operator.address = \"cli\"");
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("a.png");
    std::fs::write(&png, b"png").unwrap();
    let e = send_files(router(&fx, &[]), "operator", &[&png], 7).unwrap_err();
    assert_eq!(e, "files are not supported on cli. Send the text without files.");
    assert_eq!(fx.sent_count(), 0);
}

#[test]
fn files_reach_an_adapter_that_takes_them_after_the_checks() {
    let extra = "channels.enabled = [\"slack\"]\noperator.address = \"slack:@me\"";
    let fx = Fx::new("slack", true, Faults::default(), extra);
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("dash.png");
    std::fs::write(&png, b"png").unwrap();
    let out = send_files(router(&fx, &[]), "operator", &[&png], 7).unwrap();
    assert_eq!(out, "sent to slack:@me as p1");
    assert_eq!(fx.posted()[0].files, ["dash.png"]);
    // A missing file, a directory, a file over 20 MB, too many files: an
    // Error that names the fix, and nothing posted.
    let missing = dir.path().join("gone.png");
    let e = send_files(router(&fx, &[]), "operator", &[&missing], 8).unwrap_err();
    assert!(e.starts_with(&format!("cannot attach {}: ", missing.display())), "{e}");
    let e = send_files(router(&fx, &[]), "operator", &[dir.path()], 9).unwrap_err();
    assert!(e.ends_with("it is not a regular file. Give the path of a file."), "{e}");
    let big = dir.path().join("big.png");
    std::fs::File::create(&big).unwrap().set_len(super::super::MAX_FILE_BYTES + 1).unwrap();
    let e = send_files(router(&fx, &[]), "operator", &[&big], 10).unwrap_err();
    assert!(e.contains("over the limit of 20 MB (20971520 bytes) per file"), "{e}");
    let many: Vec<&Path> = std::iter::repeat_n(png.as_path(), 11).collect();
    let e = send_files(router(&fx, &[]), "operator", &many, 11).unwrap_err();
    assert!(e.starts_with("send attaches at most 10 files, and files has 11."), "{e}");
    assert_eq!(fx.sent_count(), 1);
}
