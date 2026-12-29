//! The `dashboard` adapter (`fleetd/dashboard.md`, "The dashboard
//! channel"): its items come through the Slack adapter's inbound task, and
//! it runs the channel contract suite as a rerun channel (`verify` always
//! says `NotHappened`).

use daffy_core::Timestamp;
use daffy_core::channels::{AdapterError, Router, SentId};
use daffy_core::fleet::dashboard_channel::{self, By};
use daffy_core::log::payloads::{
    EffectPolicy, Outcome, OutputBody, StepCompleted, StepKind, StepOutput, StepStarted, ToolCall,
    ToolOutput, WakeVerdict,
};
use daffy_core::log::{NewEvent, StepLink};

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

/// A `msg_id` for the contract's message id: its bytes in hex, padded to
/// the 32 digits fleetd renders.
fn msg_id(id: &str) -> String {
    let mut hex = String::with_capacity(32);
    for b in id.bytes() {
        hex.push(char::from_digit(u32::from(b >> 4), 16).unwrap_or('0'));
        hex.push(char::from_digit(u32::from(b & 0xf), 16).unwrap_or('0'));
    }
    hex.truncate(32);
    format!("{hex:0<32}")
}

/// The queued event of a contract message: the sender is the login's email,
/// so the item's sender is the one the medium shows.
fn dashboard_event(msg: &Inbound) -> Value {
    json!({"msg_id": msg_id(&msg.id), "text": msg.text, "user": "usr-op", "email": msg.sender,
           "sent_at": 42})
}

/// What the step runner logs for a `send` step: `step_started` with the
/// input, then `step_completed` with `outcome` and the tool's output.
fn send_step(store: &Mutex<Store>, input: Value, output: &str) {
    let mut store = store.lock().unwrap();
    let started = StepStarted {
        kind: StepKind::Tool {
            name: "send".into(),
            call: ToolCall { model_step: Seq(1), tool_use_id: "t1".into() },
        },
        input,
        policy: EffectPolicy::Verify,
        attempt: 1,
    };
    let id =
        store.append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This)).unwrap();
    let out = ToolOutput {
        body: OutputBody::Text { text: output.into() },
        is_error: false,
        view: None,
        blocked_by: None,
    };
    let done = StepCompleted {
        outcome: Outcome::Ok,
        output: StepOutput::Tool(out),
        duration_ms: 3,
        verified: false,
    };
    store.append(NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(id))).unwrap();
}

/// The `dashboard` adapter with the step runner's writes of a `send`: the
/// page's transcript is the medium, so a reply is the log's `send` step.
struct Stepped {
    inner: Arc<dyn Channel>,
    store: Arc<Mutex<Store>>,
}

impl Channel for Stepped {
    fn family(&self) -> &'static str {
        self.inner.family()
    }

    fn start(&self, inbox: Arc<dyn InboxHandle>) -> Result<(), AdapterError> {
        self.inner.start(inbox)
    }

    fn send(&self, to: &Address, msg: &Outgoing, key: &IdemKey) -> Result<SentId, AdapterError> {
        let id = self.inner.send(to, msg, key)?;
        let input = json!({"to": to.to_string(), "text": msg.text});
        send_step(&self.store, input, &format!("sent to {to} as {}", id.0));
        Ok(id)
    }

    fn verify(&self, to: &Address, key: &IdemKey, started: Option<Timestamp>) -> VerifyResult {
        self.inner.verify(to, key, started)
    }

    fn meta_schema(&self) -> Value {
        self.inner.meta_schema()
    }

    fn max_text(&self) -> usize {
        self.inner.max_text()
    }
}

/// One agent `pm` with its `dashboard` adapter, as a contract [`Fixture`]:
/// the fake fleetd's queue is the inbound side and the replica the outbound.
struct DashboardFx {
    fx: SlackFx,
}

impl DashboardFx {
    fn new() -> Self {
        Self { fx: dashboard_only() }
    }

    /// The agent's messages on the page, read as the page does: from the
    /// replica's transcript.
    fn transcript(&self) -> Vec<Reply> {
        let path = self.fx.store.lock().unwrap().path().to_owned();
        let page = dashboard_channel::transcript(&path, None, 100).unwrap_or_default();
        page.messages
            .into_iter()
            .filter(|m| matches!(m.by, By::Agent(_)))
            .map(|m| Reply { text: m.text, thread: None })
            .collect()
    }
}

impl Fixture for DashboardFx {
    fn store(&self) -> Arc<Mutex<Store>> {
        self.fx.store.clone()
    }

    fn channel(&self) -> Arc<dyn Channel> {
        let inner: Arc<dyn Channel> = Arc::new(DashboardChannel::new(self.fx.channel.clone()));
        Arc::new(Stepped { inner, store: self.fx.store.clone() })
    }

    fn definition(&self) -> Definition {
        self.fx.def.clone()
    }

    fn threads(&self) -> bool {
        false
    }

    fn verifies(&self) -> bool {
        false
    }

    fn inbound(&mut self, msg: &Inbound, lose_receipt: bool) -> Result<(), String> {
        self.fx.fleetd.0.lock().unwrap().lose_acks = lose_receipt;
        let id = self.fx.fleetd.push_as("dashboard", &dashboard_event(msg));
        until("the item is acked", || {
            self.fx.fleetd.0.lock().unwrap().acks.iter().any(|a| a.contains(&id))
        })
    }

    fn restart(&mut self) -> Result<(), String> {
        self.fx.restart()
    }

    fn replies(&self, _msg: &Inbound) -> Vec<Reply> {
        self.transcript()
    }

    fn sent_count(&self) -> usize {
        self.transcript().len()
    }
}

/// The channel contract suite (`core/channels.md`, "Tests") against the
/// `dashboard` adapter: a rerun channel, whose `verify` never says
/// `Happened`, so recovery reruns each send.
#[test]
fn dashboard_passes_the_channel_contract() {
    let failures = contract::run(DashboardFx::new);
    assert!(failures.is_empty(), "{failures:#?}");
}
