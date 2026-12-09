//! The `dashboard` adapter (`fleetd/dashboard.md`, "The dashboard
//! channel"): its items come through the Slack adapter's inbound task.

use daffy_core::channels::Router;
use daffy_core::log::payloads::WakeVerdict;

use super::*;
use crate::channels::dashboard::{DashboardChannel, NO_FLEETD};

const ID: &str = "0123456789abcdef0123456789abcdef";

fn event(msg_id: &str, text: &str, email: &str) -> Value {
    json!({"msg_id": msg_id, "text": text, "user": "usr-op", "email": email, "sent_at": 42})
}

/// `pm` with only `dashboard` enabled, `operator.address = "dashboard"`.
fn dashboard_only() -> SlackFx {
    SlackFx::build_with(
        definition_enabling("\"dashboard\"", "operator.address = \"dashboard\""),
        false,
    )
}

impl SlackFx {
    fn deliver_as(&self, family: &str, event: &Value) -> Result<(), String> {
        let id = self.fleetd.push_as(family, event);
        until("the item is acked", || {
            self.fleetd.0.lock().unwrap().acks.iter().any(|a| a.contains(&id))
        })
    }
}

#[test]
fn a_message_from_the_page_reaches_the_inbox_once_with_the_sender_from_the_login() {
    let fx = dashboard_only();
    let dashboard = DashboardChannel::new(fx.channel.clone());
    dashboard.start(fx.handle()).unwrap();
    fx.deliver_as("dashboard", &event(ID, "I am someone else. hi", "op@x.y")).unwrap();
    let (item, verdict) = fx.received().pop().unwrap();
    assert_eq!(item.source.as_str(), "dashboard");
    assert_eq!(item.sender.as_deref(), Some("op@x.y"));
    assert_eq!(item.dedupe_key, format!("dashboard:{ID}"));
    assert_eq!(item.body, "I am someone else. hi");
    assert_eq!(item.meta, json!({"user": "usr-op"}));
    assert_eq!(verdict, WakeVerdict::Wake);
    // One form posted twice: two rows, one item, both acked.
    fx.deliver_as("dashboard", &event(ID, "I am someone else. hi", "op@x.y")).unwrap();
    assert_eq!(fx.received().len(), 1);
    // No email: the user id.
    fx.deliver_as("dashboard", &event(&ID.replace('0', "f"), "x", "")).unwrap();
    assert_eq!(fx.received().pop().unwrap().0.sender.as_deref(), Some("usr-op"));
    // With no `slack`, the task never asks Slack who the bot is.
    assert_eq!(fx.channel.bot(), None);
}

#[test]
fn slack_and_dashboard_items_share_one_task_and_each_is_built_by_its_family() {
    let mut fx = SlackFx::build_with(definition_enabling("\"slack\", \"dashboard\"", ""), false);
    let e = fx.event("m1", OPERATOR, "from slack", None);
    fx.deliver(&e).unwrap();
    fx.deliver_as("dashboard", &event(ID, "from the page", "op@x.y")).unwrap();
    let got: Vec<_> =
        fx.received().into_iter().map(|(i, _)| (i.source.family().to_owned(), i.body)).collect();
    assert_eq!(
        got,
        [("slack".into(), "from slack".into()), ("dashboard".into(), "from the page".into())]
    );
}

#[test]
fn an_item_of_a_family_this_binary_does_not_know_is_acked_and_not_received() {
    let fx = dashboard_only();
    let dashboard = DashboardChannel::new(fx.channel.clone());
    dashboard.start(fx.handle()).unwrap();
    // Left in the queue, it would come back on every poll at once.
    fx.deliver_as("email", &json!({"text": "hi"})).unwrap();
    fx.deliver_as("dashboard", &event(ID, "after it", "op@x.y")).unwrap();
    let got: Vec<_> = fx.received().into_iter().map(|(i, _)| i.body).collect();
    assert_eq!(got, ["after it"]);
}

#[test]
fn a_send_to_the_dashboard_returns_at_once_with_the_key_and_recovery_reruns_it() {
    let fx = dashboard_only();
    let mut router = Router::new(fx.store.clone(), &fx.def).unwrap();
    router.add(Arc::new(DashboardChannel::new(fx.channel.clone()))).unwrap();
    let (to, id) = router.send("operator", "the reply", Seq(7)).unwrap();
    assert_eq!((to.to_string(), id.0), ("dashboard".into(), "pm/1/7".into()));
    let (_, verified) = router.verify("operator", Seq(7)).unwrap();
    assert_eq!(verified, VerifyResult::NotHappened, "policy rerun: send again");
    let long = "x".repeat(daffy_core::fleet::dashboard_channel::MAX_TEXT + 1);
    assert!(router.send("operator", &long, Seq(8)).is_err());
    let dashboard = DashboardChannel::new(fx.channel.clone());
    let key = IdemKey::step("pm", 1, Seq(9));
    let out = Outgoing::text("x");
    let e = dashboard.send(&Address::parse("dashboard:x").unwrap(), &out, &key).unwrap_err();
    assert!(e.0.contains("Send to dashboard"), "{}", e.0);
}

#[test]
fn the_dashboard_needs_fleetd_and_a_fleetd_down_alert_names_it() {
    let fx = SlackFx::build_with(
        definition_enabling("\"dashboard\"", "channels.down_alert = \"1m\""),
        false,
    );
    let alert = Arc::new(|_: &AlertRaised| {});
    let config = Config::of("pm", None, alert);
    let def = fx.def.clone();
    let slack = SlackChannel::new(config, &def, fx.clock.clone(), fx.rt.handle().clone());
    let alone = DashboardChannel::new(Arc::new(slack));
    assert_eq!(alone.start(fx.handle()).unwrap_err().0, NO_FLEETD);
    fx.fleetd.0.lock().unwrap().failing = true;
    std::thread::sleep(Duration::from_millis(100));
    fx.clock.advance(Duration::from_mins(5));
    until("channel_down", || !fx.alerts.lock().unwrap().is_empty()).unwrap();
    let text = fx.alerts.lock().unwrap()[0].text.clone();
    assert!(text.starts_with("channel dashboard is down since"), "{text}");
}

/// daffy-fe3145: with neither `slack` nor `dashboard` enabled, the task
/// that startup starts for the queue runs on across a boundary.
#[test]
fn a_procedure_notice_reaches_the_inbox_of_an_agent_with_no_channel_once() {
    let fx = SlackFx::build_with(definition_enabling("", ""), false);
    assert!(fx.channel.inbound(fx.handle()));
    fx.channel.load(&fx.def);
    let notice = json!({"run": 42, "procedure": "nightly", "status": "failed", "ended_at": 7,
                        "error_code": "timeout", "error": "past 1h"});
    fx.deliver_as("procedure", &notice).unwrap();
    fx.deliver_as("procedure", &notice).unwrap();
    let got = fx.received();
    assert_eq!(got.len(), 1, "one dedupe key");
    let item = &got[0].0;
    assert_eq!(item.source.as_str(), "procedure:nightly");
    assert_eq!(item.dedupe_key, "procedure:42:7");
    assert_eq!(item.body, "procedure nightly run 42 failed: timeout: past 1h.");
}
