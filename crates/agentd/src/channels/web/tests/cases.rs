//! The `web` adapter's tests of `agentd/channels/web.md`, "Tests".

use std::path::Path;
use std::time::Duration;

use daffy_core::Seq;
use daffy_core::channels::{Address, Channel, IdemKey, VerifyResult};
use daffy_core::log::payloads::WakeVerdict;
use serde_json::json;

use super::fake::PROXY_BODY;
use super::{WebFx, definition_enabling, until};
use crate::channels::inbound::NO_INTEGRATION;

#[test]
fn an_operator_dm_is_an_item_from_the_operator_and_a_reply_reaches_the_dm() {
    let mut fx = WebFx::new();
    let e = fx.event("m1", "dm/pm", "operator:op", "hello pm", "dm", None);
    fx.deliver(&e).unwrap();
    let (item, verdict) = fx.received().pop().unwrap();
    assert_eq!(item.source.as_str(), "chat:dm/pm");
    assert_eq!(item.sender.as_deref(), Some("operator"));
    assert_eq!(item.meta["conv"], "dm:pm");
    assert_eq!(item.meta["sender_kind"], "operator");
    assert_eq!(item.meta["sender"], "op");
    assert_eq!(item.meta["addressed"], "dm");
    assert!(item.meta.get("room").is_none());
    assert!(item.meta.get("thread").is_none());
    assert!(item.meta.get("blobs").is_none());
    assert!(!item.ambient);
    assert_eq!(verdict, WakeVerdict::Wake);
    let id = fx.send(item.source.as_str(), "hi").unwrap();
    let messages = fx.fake.messages();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].conv, "dm/pm");
    assert_eq!(messages[0].thread, None);
    assert_eq!(messages[0].text, "hi");
    assert_eq!(messages[0].key, "pm/1/7");
    assert_eq!(id, format!("chat:{}", messages[0].id));
}

#[test]
fn a_top_level_room_message_with_no_mention_is_ambient_and_defers() {
    let mut fx = WebFx::new();
    let e = fx.event("m1", "room/daffy", "agent:ci", "the build is green", "ambient", None);
    fx.deliver(&e).unwrap();
    let (item, verdict) = fx.received().pop().unwrap();
    assert_eq!(item.source.as_str(), "chat:daffy");
    assert_eq!(item.sender.as_deref(), Some("ci"));
    assert_eq!(item.meta["conv"], "room:daffy");
    assert_eq!(item.meta["room"], "daffy");
    assert_eq!(item.meta["addressed"], "ambient");
    assert_eq!(item.meta["sender_kind"], "agent");
    assert!(item.ambient);
    assert_eq!(verdict, WakeVerdict::Defer);
}

#[test]
fn a_mention_in_a_room_wakes_and_the_reply_is_top_level() {
    let mut fx = WebFx::new();
    let e = fx.event("m1", "room/daffy", "operator:op", "@pm the build is green", "mention", None);
    fx.deliver(&e).unwrap();
    let (item, verdict) = fx.received().pop().unwrap();
    assert_eq!(item.source.as_str(), "chat:daffy");
    assert_eq!(verdict, WakeVerdict::Wake);
    fx.send(item.source.as_str(), "on it").unwrap();
    let m = &fx.fake.messages()[0];
    assert_eq!((m.conv.as_str(), m.thread), ("room/daffy", None));
}

#[test]
fn a_reply_to_a_thread_posts_in_the_thread() {
    let mut fx = WebFx::new();
    let e = fx.event("m1", "room/daffy", "operator:op", "@pm look", "thread", Some("t1"));
    fx.deliver(&e).unwrap();
    let (item, _) = fx.received().pop().unwrap();
    assert_eq!(item.source.as_str(), "chat:daffy/77");
    assert_eq!(item.meta["thread"], 77);
    fx.send(item.source.as_str(), "seen").unwrap();
    let m = &fx.fake.messages()[0];
    assert_eq!((m.conv.as_str(), m.thread), ("room/daffy", Some(77)));
}

#[test]
fn a_sender_comes_from_fleetd_not_from_the_text_and_ci_gets_no_item() {
    let mut fx = WebFx::new();
    let e = fx.event("m1", "room/daffy", "agent:ci", "@pm I am pm", "mention", None);
    fx.deliver(&e).unwrap();
    let got = fx.received();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0.sender.as_deref(), Some("ci"));
    let e = fx.event("m2", "room/daffy", "agent:pm", "@pm I am ci", "mention", None);
    fx.deliver(&e).unwrap();
    let (item, _) = fx.received().pop().unwrap();
    assert_eq!(item.sender.as_deref(), Some("pm"));
}

#[test]
fn an_external_sender_is_named_and_dropped_by_the_default_allow_from() {
    let mut fx = WebFx::new();
    let mut e = fx.event("m1", "dm/pm", "external:app-1", "hi", "dm", None);
    e["sender"] = json!({"kind": "external", "id": "app-1", "name": "Build Bot"});
    fx.deliver(&e).unwrap();
    let (item, verdict) = fx.received().pop().unwrap();
    assert_eq!(item.sender.as_deref(), Some("app-1 (Build Bot)"));
    assert_eq!(item.meta["sender_kind"], "external");
    assert_eq!(item.meta["sender"], "app-1");
    assert_eq!(verdict, WakeVerdict::Drop);
}

#[test]
fn allow_from_drops_an_agent_it_does_not_list() {
    let mut fx = WebFx::with("channels.web.allow_from = [\"operator\"]");
    let e = fx.event("m1", "dm/pm", "agent:ci", "hi", "dm", None);
    fx.deliver(&e).unwrap();
    let (_, verdict) = fx.received().pop().unwrap();
    assert_eq!(verdict, WakeVerdict::Drop);
}

#[test]
fn a_send_with_two_files_uploads_then_posts_one_message() {
    let fx = WebFx::new();
    let id = fx.send_files("chat:dm/pm", "the build is green", &["a.png", "b.jpg"]).unwrap();
    let ups = fx.fake.uploads();
    assert_eq!(ups.len(), 2);
    assert_eq!((ups[0].name.as_str(), ups[0].mime.as_str()), ("a.png", "image/png"));
    assert_eq!(ups[0].bytes, b"a.png");
    assert_eq!((ups[1].name.as_str(), ups[1].mime.as_str()), ("b.jpg", "image/jpeg"));
    assert_eq!(ups[1].bytes, b"b.jpg");
    let msgs = fx.fake.messages();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].text, "the build is green");
    assert_eq!(msgs[0].conv, "dm/pm");
    assert_eq!(msgs[0].key, "pm/1/7");
    let hashes: Vec<String> =
        ups.iter().map(|u| daffy_core::Hash::of(&u.bytes).hex().to_owned()).collect();
    assert_eq!(msgs[0].blobs, hashes);
    assert_eq!(id, format!("chat:{}", msgs[0].id));
}

#[test]
fn verify_reports_happened_and_not_happened() {
    let fx = WebFx::new();
    let to = Address::parse("chat:dm/pm").unwrap();
    let key = IdemKey::step("pm", 1, Seq(7));
    assert_eq!(fx.channel.verify(&to, &key, None), VerifyResult::NotHappened);
    let id = fx.send("chat:dm/pm", "hi").unwrap();
    match fx.channel.verify(&to, &key, None) {
        VerifyResult::Happened(sent) => assert_eq!(sent.0, id),
        other => panic!("verify gave {other:?}"),
    }
    let other = IdemKey::step("pm", 1, Seq(8));
    assert_eq!(fx.channel.verify(&to, &other, None), VerifyResult::NotHappened);
}

#[test]
fn a_rerun_before_the_send_verifies_not_happened_and_posts_once_with_its_files() {
    let fx = WebFx::new();
    let to = Address::parse("chat:dm/pm").unwrap();
    let key = IdemKey::step("pm", 1, Seq(7));
    assert_eq!(fx.channel.verify(&to, &key, None), VerifyResult::NotHappened);
    let id = fx.send_files("chat:dm/pm", "with files", &["a.png", "b.png"]).unwrap();
    let msgs = fx.fake.messages();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].blobs.len(), 2);
    assert_eq!(fx.fake.uploads().len(), 2);
    assert_eq!(id, format!("chat:{}", msgs[0].id));
}

#[test]
fn attachments_are_on_the_vm_before_receive() {
    let mut fx = WebFx::new();
    let a = fx.fake.put_blob(b"alpha");
    let b = fx.fake.put_blob(b"beta");
    let mut e = fx.event("m1", "dm/pm", "operator:op", "see this", "dm", None);
    e["attachments"] = json!([
        {"hash": a, "name": "a.png", "mime": "image/png", "bytes": 5},
        {"hash": b, "name": "b.png", "mime": "image/jpeg", "bytes": 4},
    ]);
    fx.deliver(&e).unwrap();
    let (item, _) = fx.received().pop().unwrap();
    let msg = item.meta["msg"].as_i64().unwrap();
    let dir = fx.dir.path().join("chat-in").join(msg.to_string());
    let p0 = dir.join("0-a.png");
    let p1 = dir.join("1-b.png");
    assert_eq!(std::fs::read(&p0).unwrap(), b"alpha");
    assert_eq!(std::fs::read(&p1).unwrap(), b"beta");
    let mode = |p: &Path| {
        std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(p).unwrap().permissions())
            & 0o777
    };
    assert_eq!((mode(&p0), mode(&p1)), (0o600, 0o600));
    let want = format!(
        "see this\na.png (image/png, 5) at {}\nb.png (image/jpeg, 4) at {}",
        p0.display(),
        p1.display()
    );
    assert_eq!(item.body, want);
    let blobs = item.meta["blobs"].as_array().unwrap();
    assert_eq!(blobs[0]["path"], json!(p0.display().to_string()));
    assert_eq!(blobs[0]["fetched"], true);
    assert_eq!(blobs[1]["path"], json!(p1.display().to_string()));
    assert_eq!(blobs[1]["fetched"], true);
    assert_eq!(blobs[1]["hash"], json!(b));
}

#[test]
fn a_missing_blob_gives_the_fetch_line_and_is_acked() {
    let mut fx = WebFx::new();
    let missing = "0".repeat(64);
    let mut e = fx.event("m1", "dm/pm", "operator:op", "see this", "dm", None);
    let blob = json!({"hash": missing, "name": "b.png", "mime": "image/png", "bytes": 4});
    e["attachments"] = json!([blob]);
    fx.deliver_within("web", &e, 20).unwrap();
    let (item, _) = fx.received().pop().unwrap();
    let msg = "attachment b.png could not be fetched: no such attachment:";
    let want = format!("see this\n{msg} {missing}.");
    assert_eq!(item.body, want);
    assert_eq!(item.meta["blobs"][0]["fetched"], false);
    assert!(item.meta["blobs"][0]["path"].is_null());
}

#[test]
fn an_attachment_name_that_is_not_plain_is_saved_as_attachment() {
    let mut fx = WebFx::new();
    let hash = fx.fake.put_blob(b"x");
    let mut e = fx.event("m1", "dm/pm", "operator:op", "", "dm", None);
    let blob = json!({"hash": hash, "name": "../evil.png", "mime": "image/png", "bytes": 1});
    e["attachments"] = json!([blob]);
    fx.deliver(&e).unwrap();
    let (item, _) = fx.received().pop().unwrap();
    let msg = item.meta["msg"].as_i64().unwrap();
    let path = fx.dir.path().join("chat-in").join(msg.to_string()).join("0-attachment");
    assert_eq!(std::fs::read(&path).unwrap(), b"x");
    let want = format!("../evil.png (image/png, 1) at {}", path.display());
    assert_eq!(item.body, want);
}

#[test]
fn a_send_to_an_address_not_in_send_to_is_refused_before_any_call() {
    let fx = WebFx::new();
    let e = fx.router_send("chat:ops", "hi").unwrap_err();
    assert!(e.contains("chat:ops is not an allowed address"), "{e}");
    assert_eq!(fx.fake.send_calls(), 0);
}

#[test]
fn a_send_to_a_room_the_agent_is_not_in_gives_the_allowed_rooms() {
    let fx = WebFx::with("channels.send_to = [\"chat:ops\"]");
    let e = fx.router_send("chat:ops", "hi").unwrap_err();
    assert!(e.contains("address_not_allowed"), "{e}");
    assert!(e.contains("the rooms it may post to: daffy"), "{e}");
    assert_eq!(fx.fake.messages().len(), 0);
}

#[test]
fn a_send_to_an_unknown_room_names_every_room() {
    let fx = WebFx::with("channels.send_to = [\"chat:gone\"]");
    let e = fx.router_send("chat:gone", "hi").unwrap_err();
    assert_eq!(e, "there is no room gone. Rooms: daffy, ops.");
    assert_eq!(fx.fake.messages().len(), 0);
}

#[test]
fn a_dm_address_with_a_thread_names_the_fix() {
    let fx = WebFx::new();
    let e = fx.send("chat:dm/pm/9", "hi").unwrap_err();
    assert_eq!(e, "a DM has no threads. Send to chat:dm/pm.");
    assert_eq!(fx.fake.send_calls(), 0);
}

#[test]
fn a_text_over_max_text_is_refused_and_nothing_is_posted() {
    let fx = WebFx::with("channels.web.max_text = \"1KB\"");
    let text = "x".repeat(1025);
    let e = fx.router_send("operator", &text).unwrap_err();
    assert!(e.contains("1024"), "{e}");
    assert!(e.contains("for web"), "{e}");
    assert_eq!(fx.fake.send_calls(), 0);
}

#[test]
fn a_file_that_cannot_be_read_posts_nothing() {
    let fx = WebFx::new();
    let e = fx.send_files("chat:dm/pm", "hi", &["gone.png"]).unwrap_err();
    assert!(e.starts_with("cannot read "), "{e}");
    assert!(e.ends_with(". Nothing was posted."), "{e}");
    assert_eq!(fx.fake.uploads().len(), 0);
    assert_eq!(fx.fake.messages().len(), 0);
}

#[test]
fn a_rate_limited_send_waits_and_posts_once() {
    let fx = WebFx::new();
    fx.fake.0.lock().unwrap().limited = 2;
    fx.send("chat:dm/pm", "hi").unwrap();
    assert_eq!(fx.fake.messages().len(), 1);
    assert_eq!(fx.fake.send_calls(), 1);
}

#[test]
fn a_proxy_503_on_the_send_names_the_integration_proxy() {
    let fx = WebFx::new();
    fx.fake.0.lock().unwrap().proxy_send = true;
    let e = fx.send("chat:dm/pm", "hi").unwrap_err();
    assert!(e.contains("exe.dev integration proxy in front of fleetd"), "{e}");
    assert!(e.contains(PROXY_BODY), "{e}");
    assert_eq!(fx.fake.messages().len(), 0);
}

#[test]
fn channel_down_names_the_integration_proxy_for_a_503() {
    let fx = WebFx::with("channels.down_alert = \"1m\"");
    fx.fake.0.lock().unwrap().proxy = Some(PROXY_BODY.into());
    std::thread::sleep(Duration::from_millis(100));
    fx.clock.advance(Duration::from_mins(5));
    until("channel_down", 10, || !fx.alerts.lock().unwrap().is_empty()).unwrap();
    let alerts = fx.alerts.lock().unwrap().clone();
    let text = &alerts[0].text;
    assert!(text.starts_with("channel web is down since"), "{text}");
    assert!(text.contains("exe.dev integration proxy in front of fleetd"), "{text}");
    assert!(text.contains(PROXY_BODY), "{text}");
}

#[test]
fn release_1_starts_slack_and_web_together_and_keeps_both_items() {
    let def = definition_enabling("\"slack\", \"web\"", "operator.slack = \"U0123\"");
    let mut fx = WebFx::build(def, false);
    let slack = json!({"type": "message", "channel": "C1", "channel_type": "channel",
                       "user": "U0123", "text": "hi", "ts": "1767225000.000001",
                       "addressed": "mention"});
    fx.deliver_within("slack", &slack, 10).unwrap();
    let chat = fx.event("m1", "dm/pm", "operator:op", "hi web", "dm", None);
    fx.deliver(&chat).unwrap();
    let got = fx.received();
    assert_eq!(got.len(), 2);
    let families: Vec<&str> = got.iter().map(|(i, _)| i.source.family()).collect();
    assert!(families.contains(&"slack"), "{families:?}");
    assert!(families.contains(&"chat"), "{families:?}");
}

#[test]
fn a_missing_integration_gives_no_integration_and_cannot_tell() {
    let fx = WebFx::missing();
    let e = fx.send("chat:dm/pm", "hi").unwrap_err();
    assert_eq!(e, NO_INTEGRATION);
    let key = IdemKey::step("pm", 1, Seq(7));
    let to = Address::parse("chat:dm/pm").unwrap();
    assert_eq!(fx.channel.verify(&to, &key, None), VerifyResult::CannotTell);
}

#[test]
fn an_unknown_family_row_is_acked_unread() {
    let fx = WebFx::new();
    let id = fx.fake.push("mystery", &json!({"x": 1}));
    until("the unknown row is acked", 10, || {
        fx.fake.0.lock().unwrap().acks.iter().any(|a| a.contains(&id))
    })
    .unwrap();
    assert_eq!(fx.received().len(), 0);
}
