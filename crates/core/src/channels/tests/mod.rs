//! Tests for `core/channels.md`. A fake adapter over a fake medium runs the
//! contract suite; the shared tests drive the `send` tool through a
//! [`Router`]. Every store is a real SQLite file; every time is fake.

mod contract;
mod shared;

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::TempDir;

use super::contract::{Fixture, Inbound, Reply};
use super::{
    AdapterError, Address, Channel, IdemKey, InboxHandle, Outgoing, SentId, StoreInbox,
    VerifyResult,
};
use crate::definition::{self, Definition};
use crate::hooks::{Hooks, Sink};
use crate::inbox::Inbox;
use crate::log::payloads::InboxItem;
use crate::log::{Outputs, Source, Store};
use crate::{FakeClock, Timestamp};

/// The one way a broken adapter breaks the contract, so the suite's checks
/// are shown to fail.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Faults {
    #[default]
    None,
    /// A new dedupe key per delivery.
    FreshKeys,
    /// The sender from the message text.
    SenderFromText,
    /// `verify` always says `NotHappened`.
    BlindVerify,
    /// `verify` always says `Happened`, also for a message never sent.
    ClaimsHappened,
    /// Replies go to the conversation, not the thread.
    DropThread,
    /// `meta` that its own `meta_schema` refuses.
    BadMeta,
}

/// One message from the agent on the fake medium.
#[derive(Debug, Clone)]
struct Posted {
    key: String,
    id: String,
    conversation: Option<String>,
    thread: Option<String>,
    text: String,
    /// The names of its files.
    files: Vec<String>,
}

/// The fake medium: messages the agent sent, and inbound messages that
/// have no receipt yet.
#[derive(Debug, Default)]
struct Medium {
    posted: Vec<Posted>,
    unreceipted: Vec<Inbound>,
    deliveries: u32,
}

/// The fake adapter. `#c` is the one conversation of the medium.
struct Fake {
    family: &'static str,
    threads: bool,
    faults: Faults,
    medium: Arc<Mutex<Medium>>,
    inbox: Mutex<Option<Arc<dyn InboxHandle>>>,
}

const MAX_TEXT: usize = 64;

impl Fake {
    /// The address family of the fake: `web` serves `chat` addresses.
    fn address_family(&self) -> &'static str {
        if self.family == "web" { "chat" } else { self.family }
    }

    fn source(&self, m: &Inbound) -> Source {
        let family = self.address_family();
        match (&m.thread, self.threads) {
            (Some(t), true) => Source::new(format!("{family}:#c/{t}")),
            _ => Source::new(format!("{family}:#c")),
        }
    }

    /// The inbound side gets `m`: receive it, then send the receipt.
    fn on_message(&self, m: &Inbound, lose_receipt: bool) -> Result<(), String> {
        let handle = self.inbox.lock().unwrap().clone().ok_or("the adapter is not started")?;
        let mut medium = self.medium.lock().unwrap();
        medium.deliveries += 1;
        let key = if self.faults == Faults::FreshKeys {
            format!("{}-{}", m.id, medium.deliveries)
        } else {
            m.id.clone()
        };
        let sender = if self.faults == Faults::SenderFromText { "someone-else" } else { &m.sender };
        drop(medium);
        let item = InboxItem {
            source: self.source(m),
            sender: Some(sender.to_owned()),
            sent_at: Timestamp(0),
            dedupe_key: key,
            body: m.text.clone(),
            meta: if self.faults == Faults::BadMeta { json!({}) } else { json!({"ts": m.id}) },
            ambient: false,
        };
        handle.receive(item).map_err(|e| e.to_string())?;
        let mut medium = self.medium.lock().unwrap();
        if lose_receipt {
            medium.unreceipted.push(m.clone());
        } else {
            medium.unreceipted.retain(|u| u.id != m.id);
        }
        Ok(())
    }
}

impl Channel for Fake {
    fn family(&self) -> &'static str {
        self.family
    }

    fn address_family(&self) -> &'static str {
        Fake::address_family(self)
    }

    fn start(&self, inbox: Arc<dyn InboxHandle>) -> Result<(), AdapterError> {
        *self.inbox.lock().unwrap() = Some(inbox);
        Ok(())
    }

    fn send(&self, to: &Address, msg: &Outgoing, key: &IdemKey) -> Result<SentId, AdapterError> {
        if to.thread().is_some() && !self.threads {
            return Err(AdapterError(format!(
                "{} has no threads. Send to {}",
                to,
                to.without_thread()
            )));
        }
        let mut medium = self.medium.lock().unwrap();
        let id = format!("p{}", medium.posted.len() + 1);
        let thread =
            if self.faults == Faults::DropThread { None } else { to.thread().map(str::to_owned) };
        medium.posted.push(Posted {
            key: key.to_string(),
            id: id.clone(),
            conversation: to.detail().map(str::to_owned),
            thread,
            text: msg.text.clone(),
            files: msg.files.iter().map(|f| f.name.clone()).collect(),
        });
        Ok(SentId(id))
    }

    fn verify(&self, _: &Address, key: &IdemKey, _: Option<Timestamp>) -> VerifyResult {
        if self.faults == Faults::BlindVerify {
            return VerifyResult::NotHappened;
        }
        if self.faults == Faults::ClaimsHappened {
            return VerifyResult::Happened(SentId(key.to_string()));
        }
        let medium = self.medium.lock().unwrap();
        match medium.posted.iter().find(|p| p.key == key.to_string()) {
            Some(p) => VerifyResult::Happened(SentId(p.id.clone())),
            None => VerifyResult::NotHappened,
        }
    }

    fn meta_schema(&self) -> Value {
        json!({"type": "object", "properties": {"ts": {"type": "string"}}, "required": ["ts"]})
    }

    fn max_text(&self) -> usize {
        MAX_TEXT
    }

    /// As the real adapters: only `slack` takes files.
    fn files(&self) -> bool {
        self.family == "slack"
    }
}

fn definition(extra: &str) -> Definition {
    let text = format!(
        "name = \"pm\"\nrole = \"r\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"anthropic\"\noperator.slack = \"U0123\"\n{extra}\n"
    );
    definition::parse(&text).unwrap_or_else(|e| panic!("{}", definition::render(&e)))
}

/// One agent with a [`Fake`] adapter, as a contract [`Fixture`].
struct Fx {
    dir: TempDir,
    clock: Arc<FakeClock>,
    store: Arc<Mutex<Store>>,
    medium: Arc<Mutex<Medium>>,
    adapter: Arc<Fake>,
    def: Definition,
    /// Whether the adapter's `verify` can tell: false for a rerun channel.
    can_verify: bool,
}

impl Fx {
    fn new(family: &'static str, threads: bool, faults: Faults, extra: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let store = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
        let def = definition(extra);
        let medium = Arc::new(Mutex::new(Medium::default()));
        let adapter = Self::adapter(family, threads, faults, &medium);
        let mut fx = Self {
            dir,
            clock,
            store: Arc::new(Mutex::new(store)),
            medium,
            adapter,
            def,
            can_verify: true,
        };
        fx.start();
        fx
    }

    fn slack(faults: Faults) -> Self {
        Self::new("slack", true, faults, "channels.enabled = [\"slack\"]")
    }

    /// A rerun channel, as `dashboard` is: `verify` cannot tell, so it
    /// answers `NotHappened` always and the suite holds it to that.
    fn rerun(faults: Faults) -> Self {
        let mut fx = Self::new("dashboard", false, faults, "channels.enabled = [\"dashboard\"]");
        fx.can_verify = false;
        fx
    }

    fn adapter(
        family: &'static str,
        threads: bool,
        faults: Faults,
        medium: &Arc<Mutex<Medium>>,
    ) -> Arc<Fake> {
        Arc::new(Fake { family, threads, faults, medium: medium.clone(), inbox: Mutex::new(None) })
    }

    fn handle(&self) -> Arc<dyn InboxHandle> {
        let sink: Sink = Arc::new(|_: &str| {});
        let hooks = Hooks::new(
            &self.def.hooks,
            "pm",
            self.dir.path().to_owned(),
            self.dir.path().to_owned(),
            self.clock.clone(),
            sink,
        );
        let mut inbox = Inbox::new(Outputs::new(self.dir.path()));
        inbox.open();
        Arc::new(StoreInbox { store: self.store.clone(), inbox, def: self.def.clone(), hooks })
    }

    fn start(&mut self) {
        self.adapter.start(self.handle()).unwrap();
    }

    fn posted(&self) -> Vec<Posted> {
        self.medium.lock().unwrap().posted.clone()
    }
}

impl Fixture for Fx {
    fn store(&self) -> Arc<Mutex<Store>> {
        self.store.clone()
    }

    fn channel(&self) -> Arc<dyn Channel> {
        self.adapter.clone()
    }

    fn definition(&self) -> Definition {
        self.def.clone()
    }

    fn threads(&self) -> bool {
        self.adapter.threads
    }

    fn verifies(&self) -> bool {
        self.can_verify
    }

    fn inbound(&mut self, msg: &Inbound, lose_receipt: bool) -> Result<(), String> {
        self.adapter.on_message(msg, lose_receipt)
    }

    fn restart(&mut self) -> Result<(), String> {
        let a = &self.adapter;
        self.adapter = Self::adapter(a.family, a.threads, a.faults, &self.medium);
        self.start();
        let resend = std::mem::take(&mut self.medium.lock().unwrap().unreceipted);
        for m in &resend {
            self.adapter.on_message(m, false)?;
        }
        Ok(())
    }

    fn replies(&self, _msg: &Inbound) -> Vec<Reply> {
        self.posted()
            .into_iter()
            .filter(|p| p.conversation.as_deref() == Some("#c"))
            .map(|p| Reply { text: p.text, thread: p.thread })
            .collect()
    }

    fn sent_count(&self) -> usize {
        self.posted().len()
    }
}
