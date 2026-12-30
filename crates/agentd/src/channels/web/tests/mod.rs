//! The `web` adapter against a fake fleetd chat API and queue
//! (`agentd/channels/web.md`, "Tests").

mod cases;
mod fake;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use daffy_core::channels::contract::{self, Fixture, Inbound, Reply};
use daffy_core::channels::{
    Address, Attachment, Channel, IdemKey, InboxHandle, Outgoing, Router, SendTool, StoreInbox,
};
use daffy_core::definition::{self, Definition};
use daffy_core::hooks::{Hooks, Sink};
use daffy_core::inbox::Inbox;
use daffy_core::log::payloads::{AlertRaised, WakeVerdict};
use daffy_core::log::{EventKind, Outputs, Store};
use daffy_core::tools::{PlainFiles, StepCtx, Tool};
use daffy_core::{FakeClock, Seq};
use serde_json::{Value, json};
use tempfile::TempDir;

use self::fake::FakeChat;
use super::WebChatChannel;
use crate::channels::slack::{Config as SlackConfig, SlackChannel};

/// `pm`'s definition with `channels.enabled = ["web"]`.
fn definition(extra: &str) -> Definition {
    definition_enabling("\"web\"", extra)
}

/// `pm`'s definition with `channels.enabled = [<enabled>]` and the
/// operator's DM address `chat:dm/pm`.
fn definition_enabling(enabled: &str, extra: &str) -> Definition {
    let text = format!(
        "name = \"pm\"\nrole = \"r\"\nidentity = \"i\"\nmodel = \"m\"\n\
         provider.upstream = \"anthropic\"\noperator.address = \"chat:dm/pm\"\n\
         channels.enabled = [{enabled}]\n{extra}\n"
    );
    definition::parse(&text).unwrap_or_else(|e| panic!("{}", definition::render(&e)))
}

/// Waits until `f` holds, at most `secs` seconds.
fn until(what: &str, secs: u64, f: impl Fn() -> bool) -> Result<(), String> {
    let start = Instant::now();
    while !f() {
        if start.elapsed() > Duration::from_secs(secs) {
            return Err(format!("timed out waiting until {what}"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

/// One agent `pm` with its `web` adapter over a fake fleetd.
struct WebFx {
    rt: tokio::runtime::Runtime,
    dir: TempDir,
    clock: Arc<FakeClock>,
    store: Arc<Mutex<Store>>,
    def: Definition,
    fake: FakeChat,
    url: String,
    alerts: Arc<Mutex<Vec<AlertRaised>>>,
    slack: Arc<SlackChannel>,
    channel: Arc<WebChatChannel>,
    /// Each inbound id's `message_id`.
    ids: BTreeMap<String, i64>,
    next_id: i64,
}

impl WebFx {
    fn new() -> Self {
        Self::with("")
    }

    fn with(extra: &str) -> Self {
        Self::build(definition(extra), false)
    }

    /// No `fleetd` integration: every call gets a 404 from the edge.
    fn missing() -> Self {
        Self::build(definition(""), true)
    }

    fn build(def: Definition, missing: bool) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let store = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
        let (fake, url) = FakeChat::start(&rt);
        fake.0.lock().unwrap().missing = missing;
        let alerts: Arc<Mutex<Vec<AlertRaised>>> = Arc::default();
        let (slack, channel) = Self::adapters(&rt, &def, &clock, &url, &alerts, dir.path());
        let store = Arc::new(Mutex::new(store));
        let fx = Self {
            rt,
            dir,
            clock,
            store,
            def,
            fake,
            url,
            alerts,
            slack,
            channel,
            ids: BTreeMap::new(),
            next_id: 411,
        };
        assert!(fx.slack.inbound(fx.handle()));
        fx
    }

    fn adapters(
        rt: &tokio::runtime::Runtime,
        def: &Definition,
        clock: &Arc<FakeClock>,
        url: &str,
        alerts: &Arc<Mutex<Vec<AlertRaised>>>,
        data: &Path,
    ) -> (Arc<SlackChannel>, Arc<WebChatChannel>) {
        let alerts = alerts.clone();
        let alert = Arc::new(move |a: &AlertRaised| alerts.lock().unwrap().push(a.clone()));
        let mut config = SlackConfig::of("pm", Some(url), alert);
        config.slack_url = format!("http://127.0.0.1:{}", daffy_core::testing::unused_port());
        let slack = Arc::new(SlackChannel::new(config, def, clock.clone(), rt.handle().clone()));
        let web = Arc::new(WebChatChannel::new(
            "pm",
            data,
            slack.dispatcher(),
            def,
            rt.handle().clone(),
        ));
        (slack, web)
    }

    fn handle(&self) -> Arc<dyn InboxHandle> {
        let sink: Sink = Arc::new(|_: &str| {});
        let path = self.dir.path().to_owned();
        let hooks = Hooks::new(&self.def.hooks, "pm", path.clone(), path, self.clock.clone(), sink);
        let mut inbox = Inbox::new(Outputs::new(self.dir.path()));
        inbox.open();
        Arc::new(StoreInbox { store: self.store.clone(), inbox, def: self.def.clone(), hooks })
    }

    /// A chat row's event in fleetd's wire shape: `conv` is `dm/pm` or
    /// `room/daffy`, `sender` is `operator:<id>`, `agent:<name>` or
    /// `external:<id>`, and `thread` `t1` is the root message 77.
    fn event(
        &mut self,
        id: &str,
        conv: &str,
        sender: &str,
        text: &str,
        addressed: &str,
        thread: Option<&str>,
    ) -> Value {
        let msg = match self.ids.get(id) {
            Some(m) => *m,
            None => {
                self.next_id += 1;
                self.ids.insert(id.to_owned(), self.next_id);
                self.next_id
            }
        };
        let thread_id: Option<i64> = thread.map(|t| match t {
            "t1" => 77,
            other => other.parse().unwrap(),
        });
        let wake = if addressed == "ambient" { "defer" } else { "wake" };
        json!({
            "kind": "chat",
            "message_id": msg,
            "conversation": conv,
            "thread_id": thread_id,
            "sender": sender,
            "text": text,
            "attachments": [],
            "created_at": 1_767_225_000_000i64,
            "addressed": addressed,
            "wake": wake,
        })
    }

    /// Queues `event` of family `web` and waits for its ack.
    fn deliver(&self, event: &Value) -> Result<(), String> {
        self.deliver_within("web", event, 10)
    }

    /// Queues `event` of `family` and waits for its ack, at most `secs`.
    fn deliver_within(&self, family: &str, event: &Value, secs: u64) -> Result<(), String> {
        let id = self.fake.push(family, event);
        until("the item is acked", secs, || {
            self.fake.0.lock().unwrap().acks.iter().any(|a| a.contains(&id))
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

    fn router(&self) -> SendTool {
        let mut r = Router::new(self.store.clone(), &self.def).unwrap();
        r.add(self.channel.clone()).unwrap();
        SendTool(Arc::new(r))
    }

    /// `send` through the router, as the `send` tool runs it.
    fn router_send(&self, to: &str, text: &str) -> Result<String, String> {
        let clock = FakeClock::default();
        let ctx = StepCtx {
            step_id: Seq(7),
            attempt: 1,
            workdir: Path::new("."),
            clock: &clock,
            files: &PlainFiles,
        };
        self.router().run(&json!({"to": to, "text": text}), &ctx).map(|o| o.text).map_err(|e| e.0)
    }

    fn restart_adapters(&mut self) {
        let (slack, channel) = Self::adapters(
            &self.rt,
            &self.def,
            &self.clock,
            &self.url,
            &self.alerts,
            self.dir.path(),
        );
        self.slack = slack;
        self.channel = channel;
        self.fake.0.lock().unwrap().lose_acks = false;
        assert!(self.slack.inbound(self.handle()));
        until("fleetd's queue is empty", 10, || self.fake.0.lock().unwrap().items.is_empty())
            .unwrap();
    }
}

impl Fixture for WebFx {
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
        msg.sender.clone()
    }

    fn inbound(&mut self, msg: &Inbound, lose_receipt: bool) -> Result<(), String> {
        let (conv, thread) = match &msg.thread {
            Some(t) => ("room/daffy", Some(t.as_str())),
            None => ("dm/pm", None),
        };
        let sender = format!("agent:{}", msg.sender);
        let event = self.event(&msg.id, conv, &sender, &msg.text, "dm", thread);
        self.fake.0.lock().unwrap().lose_acks = lose_receipt;
        self.deliver(&event)
    }

    fn restart(&mut self) -> Result<(), String> {
        self.restart_adapters();
        Ok(())
    }

    fn replies(&self, msg: &Inbound) -> Vec<Reply> {
        let conv = if msg.thread.is_some() { "room/daffy" } else { "dm/pm" };
        self.fake
            .messages()
            .into_iter()
            .filter(|m| m.conv == conv)
            .map(|m| Reply {
                text: m.text,
                thread: if m.thread.is_some() { msg.thread.clone() } else { None },
            })
            .collect()
    }

    fn sent_count(&self) -> usize {
        self.fake.messages().len()
    }
}

#[test]
fn web_passes_the_channel_contract() {
    let failures = contract::run(WebFx::new);
    assert!(failures.is_empty(), "{failures:#?}");
}
