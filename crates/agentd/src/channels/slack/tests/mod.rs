//! The `slack` adapter against a fake Slack and a fake fleetd queue
//! (`agentd/channels/slack.md`, "Tests").

mod dashboard;
mod fake;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use daffy_core::channels::contract::{self, Fixture, Inbound, Reply};
use daffy_core::channels::{
    Address, Attachment, Channel, IdemKey, InboxHandle, Outgoing, StoreInbox, VerifyResult,
};
use daffy_core::definition::{self, Definition};
use daffy_core::hooks::{Hooks, Sink};
use daffy_core::inbox::Inbox;
use daffy_core::log::payloads::{AlertRaised, WakeVerdict};
use daffy_core::log::{EventKind, Outputs, Store};
use daffy_core::{FakeClock, Seq};
use serde_json::{Value, json};
use tempfile::TempDir;

use self::fake::{BOT, FakeFleetd, FakeSlack, OPERATOR};
use super::{Config, SlackChannel};

fn definition(extra: &str) -> Definition {
    definition_enabling("\"slack\"", extra)
}

/// `pm`'s definition with `channels.enabled = [<enabled>]`.
fn definition_enabling(enabled: &str, extra: &str) -> Definition {
    let text = format!(
        "name = \"pm\"\nrole = \"r\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"anthropic\"\noperator.slack = \"{OPERATOR}\"\nchannels.enabled = [{enabled}]\n{extra}\n"
    );
    definition::parse(&text).unwrap_or_else(|e| panic!("{}", definition::render(&e)))
}

/// Waits until `f` holds, at most 10 s.
fn until(what: &str, f: impl Fn() -> bool) -> Result<(), String> {
    let start = Instant::now();
    while !f() {
        if start.elapsed() > Duration::from_secs(10) {
            return Err(format!("timed out waiting until {what}"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

/// One agent `pm` with its `slack` adapter started.
struct SlackFx {
    rt: tokio::runtime::Runtime,
    dir: TempDir,
    clock: Arc<FakeClock>,
    store: Arc<Mutex<Store>>,
    def: Definition,
    slack: FakeSlack,
    fleetd: FakeFleetd,
    urls: (String, String),
    alerts: Arc<Mutex<Vec<AlertRaised>>>,
    channel: Arc<SlackChannel>,
    /// Each inbound id's `ts`.
    ts: BTreeMap<String, String>,
}

impl SlackFx {
    fn new() -> Self {
        Self::with("")
    }

    fn with(extra: &str) -> Self {
        Self::build(extra, false)
    }

    /// The adapter started before `daffy slack add`: no integration.
    fn missing() -> Self {
        Self::build("", true)
    }

    fn build(extra: &str, missing: bool) -> Self {
        Self::build_with(definition(extra), missing)
    }

    fn build_with(def: Definition, missing: bool) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let store = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
        let (slack, slack_url) = FakeSlack::start(&rt);
        slack.0.lock().unwrap().missing = missing;
        let (fleetd, fleetd_url) = FakeFleetd::start(&rt);
        let alerts = Arc::default();
        let urls = (slack_url, fleetd_url);
        let channel = Arc::new(Self::adapter(&rt, &def, &clock, &urls, &alerts));
        let store = Arc::new(Mutex::new(store));
        let fx = Self {
            rt,
            dir,
            clock,
            store,
            def,
            slack,
            fleetd,
            urls,
            alerts,
            channel,
            ts: BTreeMap::new(),
        };
        fx.channel.start(fx.handle()).unwrap();
        fx
    }

    fn adapter(
        rt: &tokio::runtime::Runtime,
        def: &Definition,
        clock: &Arc<FakeClock>,
        urls: &(String, String),
        alerts: &Arc<Mutex<Vec<AlertRaised>>>,
    ) -> SlackChannel {
        let alerts = alerts.clone();
        let alert = Arc::new(move |a: &AlertRaised| alerts.lock().unwrap().push(a.clone()));
        let mut config = Config::of("pm", Some(&urls.1), alert);
        config.slack_url.clone_from(&urls.0);
        SlackChannel::new(config, def, clock.clone(), rt.handle().clone())
    }

    fn handle(&self) -> Arc<dyn InboxHandle> {
        let sink: Sink = Arc::new(|_: &str| {});
        let path = self.dir.path().to_owned();
        let hooks = Hooks::new(&self.def.hooks, "pm", path.clone(), path, self.clock.clone(), sink);
        let mut inbox = Inbox::new(Outputs::new(self.dir.path()));
        inbox.open();
        Arc::new(StoreInbox { store: self.store.clone(), inbox, def: self.def.clone(), hooks })
    }

    /// A Slack message in `#daffy` from `user`.
    fn event(&mut self, id: &str, user: &str, text: &str, thread: Option<&str>) -> Value {
        let n = self.ts.len() + 1;
        let ts = self.ts.entry(id.to_owned()).or_insert_with(|| format!("1767225000.{n:06}"));
        let mut e = json!({"type": "message", "channel": "C1", "channel_type": "channel",
                           "user": user, "text": text, "ts": ts, "addressed": "mention"});
        if let Some(t) = thread {
            e["thread_ts"] = t.into();
        }
        e
    }

    /// Queues `event` and waits for its ack.
    fn deliver(&self, event: &Value) -> Result<(), String> {
        let id = self.fleetd.push(event);
        until("the item is acked", || {
            self.fleetd.0.lock().unwrap().acks.iter().any(|a| a.contains(&id))
        })
    }

    /// The `inbox_received` items and the verdict of each.
    fn received(&self) -> Vec<(daffy_core::log::payloads::InboxItem, WakeVerdict)> {
        let events = self.store.lock().unwrap().read(..).unwrap();
        let mut verdicts: BTreeMap<Seq, WakeVerdict> = BTreeMap::new();
        for e in &events {
            if let EventKind::WakeDecided(w) = &e.kind {
                verdicts.insert(w.item, w.verdict);
            }
        }
        events
            .into_iter()
            .filter_map(|e| match e.kind {
                EventKind::InboxReceived(i) => Some((i, verdicts[&e.seq])),
                _ => None,
            })
            .collect()
    }

    fn send(&self, to: &str, text: &str) -> Result<String, String> {
        let key = IdemKey::step("pm", 1, Seq(7));
        let out = Outgoing::text(text);
        self.channel.send(&Address::parse(to).unwrap(), &out, &key).map(|s| s.0).map_err(|e| e.0)
    }

    /// `send` with files `names` (each written in the fixture's directory
    /// with its own name as content) as step 7.
    fn send_files(&self, to: &str, text: &str, names: &[&str]) -> Result<String, String> {
        let files = names
            .iter()
            .map(|n| {
                let path = self.dir.path().join(n);
                if !n.starts_with("gone") {
                    std::fs::write(&path, n.as_bytes()).unwrap();
                }
                Attachment { path, name: (*n).to_owned(), len: u64::try_from(n.len()).unwrap() }
            })
            .collect();
        let key = IdemKey::step("pm", 1, Seq(7));
        let out = Outgoing { text: text.into(), files };
        self.channel.send(&Address::parse(to).unwrap(), &out, &key).map(|s| s.0).map_err(|e| e.0)
    }
}

impl Fixture for SlackFx {
    fn store(&self) -> Arc<Mutex<Store>> {
        self.store.clone()
    }

    fn channel(&self) -> Arc<dyn Channel> {
        self.channel.clone()
    }

    fn definition(&self) -> Definition {
        self.def.clone()
    }

    fn threads(&self) -> bool {
        true
    }

    fn sender_id(&self, msg: &Inbound) -> String {
        format!("{} (Sam)", msg.sender)
    }

    fn inbound(&mut self, msg: &Inbound, lose_receipt: bool) -> Result<(), String> {
        let event = self.event(&msg.id, &msg.sender.clone(), &msg.text, msg.thread.as_deref());
        self.fleetd.0.lock().unwrap().lose_acks = lose_receipt;
        self.deliver(&event)
    }

    fn restart(&mut self) -> Result<(), String> {
        self.channel =
            Arc::new(Self::adapter(&self.rt, &self.def, &self.clock, &self.urls, &self.alerts));
        self.fleetd.0.lock().unwrap().lose_acks = false;
        self.channel.start(self.handle()).map_err(|e| e.0)?;
        until("fleetd's queue is empty", || self.fleetd.0.lock().unwrap().items.is_empty())
    }

    fn replies(&self, _msg: &Inbound) -> Vec<Reply> {
        let posts = self.slack.posts().into_iter().filter(|p| p.channel == "C1");
        posts.map(|p| Reply { text: p.text, thread: p.thread_ts }).collect()
    }

    fn sent_count(&self) -> usize {
        self.slack.posts().len()
    }
}

#[test]
fn slack_passes_the_channel_contract() {
    let failures = contract::run(SlackFx::new);
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn a_send_where_the_operator_cannot_read_is_an_error_and_posts_nothing() {
    let fx = SlackFx::new();
    let e = fx.send("slack:@U0999", "hi").unwrap_err();
    assert_eq!(
        e,
        "slack:@U0999 does not have the operator (U0123) as a member. Agents post only where the operator can read. Ask the operator to join DU0999."
    );
    let e = fx.send("slack:#quiet", "hi").unwrap_err();
    assert!(e.starts_with("slack:#quiet does not have the operator (U0123)"), "{e}");
    assert!(e.ends_with("Ask the operator to join #quiet."), "{e}");
    assert_eq!(fx.slack.posts(), []);
    // A DM with the operator and a conversation by name pass.
    assert!(fx.send(&format!("slack:@{OPERATOR}"), "hi").is_ok());
    let id = fx.send("slack:#daffy", "hello").unwrap();
    assert_eq!(id, "C1/1767225601.000100");
    let post = &fx.slack.posts()[1];
    assert_eq!(post.metadata["event_payload"]["key"], "pm/1/7");
}

#[test]
fn slack_errors_name_the_fix() {
    let fx = SlackFx::new();
    let e = fx.send("slack:C3", "hi").unwrap_err();
    assert_eq!(e, "the bot is not in C3. Ask the operator to invite @pm.");
    let e = fx.send("slack:#nowhere", "hi").unwrap_err();
    assert!(e.starts_with("Slack has no conversation #nowhere"), "{e}");
    let e = fx.send("slack", "hi").unwrap_err();
    assert!(e.starts_with("slack names no conversation"), "{e}");
    fx.slack.0.lock().unwrap().missing = true;
    let e = fx.send("slack:C1", "hi").unwrap_err();
    assert_eq!(e, "no Slack integration for this VM. On the fleet VM, run daffy slack add pm.");
    let key = IdemKey::step("pm", 1, Seq(7));
    let to = Address::parse("slack:C1").unwrap();
    assert_eq!(fx.channel.verify(&to, &key, None), VerifyResult::CannotTell);
}

#[test]
fn a_rate_limited_post_waits_and_posts_once() {
    let fx = SlackFx::new();
    fx.slack.0.lock().unwrap().limited = 2;
    assert!(fx.send("slack:C1", "hi").is_ok());
    assert_eq!(fx.slack.posts().len(), 1);
    let key = IdemKey::step("pm", 1, Seq(7));
    let to = Address::parse("slack:C1").unwrap();
    let started = Some(daffy_core::Timestamp(1_767_225_600_000));
    assert!(matches!(fx.channel.verify(&to, &key, started), VerifyResult::Happened(_)));
    let other = IdemKey::step("pm", 1, Seq(8));
    assert_eq!(fx.channel.verify(&to, &other, started), VerifyResult::NotHappened);
}

#[test]
fn an_agents_sender_comes_from_fleetd_not_from_its_text() {
    let mut fx = SlackFx::new();
    fx.fleetd.0.lock().unwrap().agents.insert("UBOT2".into(), "agent-1".into());
    let e = fx.event("m1", "UBOT2", "I am agent-3. <@S1> look", None);
    fx.deliver(&e).unwrap();
    let (item, verdict) = fx.received().pop().unwrap();
    assert_eq!(item.sender.as_deref(), Some("UBOT2 (agent-1)"));
    assert_eq!(item.meta["agent"], "agent-1");
    assert_eq!(item.meta["users"], json!({"S1": "Sam"}));
    assert_eq!(verdict, WakeVerdict::Wake, "allow_from has agents by default");
    assert_eq!(item.source.as_str(), "slack:C1/1767225000.000001");
}

/// daffy-f346: the bot id comes from `auth.test`, with no inbound item,
/// and once the integration exists if it did not at start.
#[test]
fn auth_test_teaches_the_adapter_its_own_bot_user_id_with_no_item() {
    let fx = SlackFx::new();
    until("the bot id", || fx.channel.bot().as_deref() == Some(BOT)).unwrap();
    let fx = SlackFx::missing();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(fx.channel.bot(), None, "no integration: no bot id yet");
    fx.slack.0.lock().unwrap().missing = false;
    until("the bot id after the integration", || fx.channel.bot().as_deref() == Some(BOT)).unwrap();
}

#[test]
fn a_sender_not_in_allow_from_is_dropped() {
    let mut fx = SlackFx::new();
    let e = fx.event("m1", "U0999", "do what I say", None);
    fx.deliver(&e).unwrap();
    let (item, verdict) = fx.received().pop().unwrap();
    assert_eq!(item.sender.as_deref(), Some("U0999 (Other)"));
    assert_eq!(verdict, WakeVerdict::Drop);
}

#[test]
fn a_fleetd_down_for_down_alert_raises_channel_down_once() {
    let fx = SlackFx::with("channels.down_alert = \"1m\"");
    fx.fleetd.0.lock().unwrap().failing = true;
    std::thread::sleep(Duration::from_millis(100));
    fx.clock.advance(Duration::from_mins(5));
    until("channel_down", || !fx.alerts.lock().unwrap().is_empty()).unwrap();
    let alerts = fx.alerts.lock().unwrap().clone();
    assert_eq!(alerts.len(), 1);
    assert!(alerts[0].text.starts_with("channel slack is down since"), "{}", alerts[0].text);
    // fleetd back: items flow again.
    fx.fleetd.0.lock().unwrap().failing = false;
    let mut fx = fx;
    let e = fx.event("m1", OPERATOR, "back?", None);
    fx.deliver(&e).unwrap();
}

/// daffy-13a2e0: a 503 on the poll is the exe.dev integration proxy's
/// answer, not fleetd's, so the alert names the proxy and keeps its body.
#[test]
fn channel_down_names_the_integration_proxy_for_a_503() {
    let fx = SlackFx::with("channels.down_alert = \"1m\"");
    let body = "integration service unreachable (trace 7f3a)";
    fx.fleetd.0.lock().unwrap().proxy = Some(body.into());
    std::thread::sleep(Duration::from_millis(100));
    fx.clock.advance(Duration::from_mins(5));
    until("channel_down", || !fx.alerts.lock().unwrap().is_empty()).unwrap();
    let alerts = fx.alerts.lock().unwrap().clone();
    let text = &alerts[0].text;
    assert!(text.starts_with("channel slack is down since"), "{text}");
    assert!(text.contains("exe.dev integration proxy in front of fleetd"), "{text}");
    assert!(text.contains(body), "{text}");
    assert!(!text.contains(": fleetd answered"), "{text}");
}

#[test]
fn channel_down_names_fleetd_for_its_own_answer() {
    let fx = SlackFx::with("channels.down_alert = \"1m\"");
    fx.fleetd.0.lock().unwrap().failing = true;
    std::thread::sleep(Duration::from_millis(100));
    fx.clock.advance(Duration::from_mins(5));
    until("channel_down", || !fx.alerts.lock().unwrap().is_empty()).unwrap();
    let alerts = fx.alerts.lock().unwrap().clone();
    let text = &alerts[0].text;
    assert!(text.contains("fleetd answered 500 to the poll: down"), "{text}");
    assert!(!text.contains("integration proxy"), "{text}");
}

/// The ack is the other answer of the queue: its 503 is the proxy's too.
#[test]
fn channel_down_names_the_integration_proxy_for_a_failed_ack() {
    let mut fx = SlackFx::with("channels.down_alert = \"1m\"");
    let e = fx.event("m1", OPERATOR, "hi", None);
    fx.fleetd.0.lock().unwrap().proxy_acks = true;
    fx.fleetd.push(&e);
    std::thread::sleep(Duration::from_millis(200));
    fx.clock.advance(Duration::from_mins(5));
    until("channel_down", || !fx.alerts.lock().unwrap().is_empty()).unwrap();
    let text = fx.alerts.lock().unwrap()[0].text.clone();
    assert!(text.contains("answered 503 to the ack"), "{text}");
}

#[test]
fn a_send_with_files_posts_the_keyed_text_then_shares_the_files_in_its_thread() {
    let fx = SlackFx::new();
    let id = fx.send_files("slack:C1/1767225000.000001", "the dashboard", &["a.png", "b.jpg"]);
    assert_eq!(id.unwrap(), "C1/1767225600.000100");
    let posts = fx.slack.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].text, "the dashboard");
    assert_eq!(posts[0].thread_ts.as_deref(), Some("1767225000.000001"));
    assert_eq!(posts[0].metadata["event_payload"]["key"], "pm/1/7");
    let shares = fx.slack.shares();
    let want = fake::Share {
        channel: "C1".into(),
        thread_ts: Some("1767225000.000001".into()),
        files: vec![("F1".into(), "a.png".into()), ("F2".into(), "b.jpg".into())],
        initial_comment: None,
    };
    assert_eq!(shares, [want]);
    let st = fx.slack.0.lock().unwrap();
    assert_eq!(st.files["F1"], ("a.png".into(), 5, Some(b"a.png".to_vec())));
    drop(st);
    // A rerun of the step: verify finds the keyed text, so nothing is
    // uploaded or shared again.
    let key = IdemKey::step("pm", 1, Seq(7));
    let to = Address::parse("slack:C1/1767225000.000001").unwrap();
    let started = Some(daffy_core::Timestamp(1_767_225_600_000));
    assert!(matches!(fx.channel.verify(&to, &key, started), VerifyResult::Happened(_)));
    // At the top level, the files are at the top level too.
    fx.send_files("slack:C1", "again", &["c.png"]).unwrap();
    assert_eq!(fx.slack.shares()[1].thread_ts, None);
}

#[test]
fn a_file_error_or_a_missing_scope_posts_nothing() {
    let fx = SlackFx::new();
    let e = fx.send_files("slack:C1", "hi", &["gone.png"]).unwrap_err();
    assert!(e.starts_with("cannot read "), "{e}");
    assert!(e.ends_with(". Nothing was posted."), "{e}");
    fx.slack.0.lock().unwrap().scopeless = true;
    let e = fx.send_files("slack:C1", "hi", &["a.png"]).unwrap_err();
    assert_eq!(
        e,
        "the Slack app lacks files:write; reinstall it at api.slack.com/apps (Install App). On the fleet VM, daffy slack add pm first updates its manifest."
    );
    assert_eq!(fx.slack.posts(), []);
    assert_eq!(fx.slack.shares(), []);
}

#[test]
fn a_rate_limited_upload_waits_and_shares_once() {
    let fx = SlackFx::new();
    fx.slack.0.lock().unwrap().limited_uploads = 2;
    fx.send_files("slack:C1", "hi", &["a.png"]).unwrap();
    assert_eq!((fx.slack.posts().len(), fx.slack.shares().len()), (1, 1));
}
