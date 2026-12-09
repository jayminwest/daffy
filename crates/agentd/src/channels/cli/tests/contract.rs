//! The channel contract suite (`core/channels.md`) with a `daffy`-like
//! client on the socket as the fake medium.
//!
//! For `cli` the log is the medium: the step runner logs the message in the
//! `send` step, and a client sees it through `follow`. The suite runs the
//! `send` tool without a step runner, so [`Stepped`] logs the step the way
//! the runner does, around the real adapter's `send`.

use std::sync::{Arc, Mutex};

use daffy_core::Timestamp;
use daffy_core::channels::contract::{self, Fixture, Inbound, Reply};
use daffy_core::channels::{
    AdapterError, Address, Channel, IdemKey, InboxHandle, Outgoing, SentId, VerifyResult,
};
use daffy_core::control::{Chat, Line};
use daffy_core::definition::Definition;
use daffy_core::log::Store;
use serde_json::{Value, json};

use super::{Agent, send_step};

/// The real adapter, plus the step runner's log writes of a `send`.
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

struct CliFx {
    agent: Agent,
    unreceipted: Vec<Inbound>,
}

impl CliFx {
    fn new() -> Self {
        Self {
            agent: Agent::with("channels.cli.max_text = \"1KB\"", |_| {}),
            unreceipted: Vec::new(),
        }
    }

    fn deliver(&self, msg: &Inbound) -> Result<(), String> {
        let answer = self.agent.request(&json!({"op": "send", "id": msg.id, "text": msg.text}));
        match answer.get("seq") {
            Some(_) => Ok(()),
            None => Err(format!("send gave {answer}")),
        }
    }
}

impl Fixture for CliFx {
    fn store(&self) -> Arc<Mutex<Store>> {
        self.agent.store.clone()
    }

    fn channel(&self) -> Arc<dyn Channel> {
        Arc::new(Stepped { inner: self.agent.channel.clone(), store: self.agent.store.clone() })
    }

    fn definition(&self) -> Definition {
        self.agent.def.clone()
    }

    fn threads(&self) -> bool {
        false
    }

    fn sender_id(&self, _msg: &Inbound) -> String {
        "operator".into()
    }

    fn inbound(&mut self, msg: &Inbound, lose_receipt: bool) -> Result<(), String> {
        self.deliver(msg)?;
        if lose_receipt {
            self.unreceipted.push(msg.clone());
        }
        Ok(())
    }

    fn restart(&mut self) -> Result<(), String> {
        self.agent.restart();
        for m in std::mem::take(&mut self.unreceipted) {
            self.deliver(&m)?;
        }
        Ok(())
    }

    fn replies(&self, _msg: &Inbound) -> Vec<Reply> {
        let mut chat = Chat::new(false);
        let mut out = Vec::new();
        for w in self.agent.follow(0, None) {
            for line in chat.push(&w.event().unwrap()) {
                if let Line::Reply { text, .. } = line {
                    out.push(Reply { text, thread: None });
                }
            }
        }
        out
    }

    fn sent_count(&self) -> usize {
        self.replies(&Inbound {
            id: String::new(),
            sender: String::new(),
            text: String::new(),
            thread: None,
        })
        .len()
    }
}

#[test]
fn cli_passes_the_channel_contract() {
    let failures = contract::run(CliFx::new);
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn send_returns_the_step_id_and_verify_says_it_happened() {
    let fx = CliFx::new();
    let ch = fx.agent.channel.clone();
    let key = IdemKey::step("pm", 1, daffy_core::Seq(42));
    let cli = Address::parse("cli").unwrap();
    let msg = Outgoing::text("hi");
    assert_eq!(ch.send(&cli, &msg, &key).unwrap(), SentId("42".into()));
    assert_eq!(ch.verify(&cli, &key, None), VerifyResult::Happened(SentId("42".into())));
    let e = ch.send(&Address::parse("cli:#x").unwrap(), &msg, &key).unwrap_err();
    assert_eq!(e.0, "cli has one address and no threads. Send to cli, not cli:#x");
    assert_eq!(ch.max_text(), 1_024);
    fx.agent.channel.load(&super::definition(""));
    assert_eq!(ch.max_text(), 102_400);
}
