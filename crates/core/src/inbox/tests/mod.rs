//! Tests for `core/inbox.md`. Each spec test has a test named after it.
//! Every store is a real SQLite file; every time comes from a `FakeClock`.

mod deliver;
mod receive;
mod timers;
mod tools;

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tempfile::TempDir;

use super::Inbox;
use crate::definition::{self, Definition};
use crate::hooks::Hooks;
use crate::log::payloads::{
    EffectPolicy, InboxDelivered, InboxItem, Outcome, StepCompleted, StepKind, StepOutput,
    StepStarted,
};
use crate::log::{Event, EventKind, NewEvent, Outputs, Source, StepLink, Store};
use crate::{Clock, FakeClock, Seq, Timestamp};

/// One agent: a DB, its inbox (open), its definition and its hooks.
struct Fx {
    dir: TempDir,
    clock: Arc<FakeClock>,
    store: Store,
    inbox: Inbox,
    def: Definition,
    hooks: Hooks,
}

fn definition(extra: &str) -> Definition {
    let text = format!(
        "name = \"pm\"\nrole = \"r\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"anthropic\"\noperator.address = \"cli\"\n{extra}\n"
    );
    definition::parse(&text).unwrap_or_else(|e| panic!("{}", definition::render(&e)))
}

impl Fx {
    fn new() -> Self {
        Self::with("")
    }

    /// An agent whose definition adds the TOML `extra`.
    fn with(extra: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::default());
        let store = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
        let mut inbox = Inbox::new(Outputs::new(dir.path()));
        inbox.open();
        let def = definition(extra);
        let hooks = Self::hooks_of(&dir, &def, &clock);
        Self { dir, clock, store, inbox, def, hooks }
    }

    fn hooks_of(dir: &TempDir, def: &Definition, clock: &Arc<FakeClock>) -> Hooks {
        let sink: crate::hooks::Sink = Arc::new(|_: &str| {});
        Hooks::new(
            &def.hooks,
            "pm",
            dir.path().to_owned(),
            dir.path().to_owned(),
            clock.clone(),
            sink,
        )
    }

    /// Replaces the definition (and its hooks) with one that adds `extra`.
    fn redefine(&mut self, extra: &str) {
        self.def = definition(extra);
        self.hooks = Self::hooks_of(&self.dir, &self.def, &self.clock);
    }

    fn now(&self) -> Timestamp {
        self.clock.now()
    }

    fn advance(&self, d: Duration) {
        self.clock.advance(d);
    }

    fn receive(&mut self, item: InboxItem) -> super::Result<Seq> {
        self.inbox.receive(&mut self.store, &self.def, &self.hooks, item)
    }

    fn deliver(&self) -> Option<InboxDelivered> {
        self.inbox.deliver(&self.store, &self.def, self.now()).unwrap()
    }

    /// `deliver`, then append the result as the loop does.
    fn deliver_commit(&mut self) -> Option<InboxDelivered> {
        let d = self.deliver()?;
        self.store.append(NewEvent::new(EventKind::InboxDelivered(d.clone()))).unwrap();
        Some(d)
    }

    fn fire_due(&mut self) -> Vec<Seq> {
        let now = self.now();
        self.inbox.fire_due(&mut self.store, &self.def, &self.hooks, now).unwrap()
    }

    fn events(&self) -> Vec<Event> {
        self.store.read(..).unwrap()
    }

    fn count(&self, kind: &str) -> usize {
        self.events().iter().filter(|e| e.kind.name() == kind).count()
    }

    fn item(&self, seq: Seq) -> InboxItem {
        match self.store.read(seq..=seq).unwrap().pop().unwrap().kind {
            EventKind::InboxReceived(item) => item,
            other => panic!("not an item: {other:?}"),
        }
    }

    /// The `wake_decided` of `item`.
    fn verdict(&self, item: Seq) -> crate::log::payloads::WakeDecided {
        self.events()
            .into_iter()
            .find_map(|e| match e.kind {
                EventKind::WakeDecided(w) if w.item == item => Some(w),
                _ => None,
            })
            .unwrap()
    }

    /// A new model step's `step_started`: its `step_id`.
    fn step(&mut self) -> Seq {
        let started = StepStarted {
            kind: StepKind::Model,
            input: json!({}),
            policy: EffectPolicy::Rerun,
            attempt: 1,
        };
        self.store
            .append(NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This))
            .unwrap()
    }

    /// A model step that starts and completes now.
    fn model_step(&mut self) {
        let step = self.step();
        let done = StepCompleted {
            outcome: Outcome::Error,
            output: StepOutput::Failed { error: "x".into() },
            duration_ms: 1,
            verified: false,
        };
        self.store
            .append(NewEvent::new(EventKind::StepCompleted(done)).step(StepLink::Of(step)))
            .unwrap();
    }
}

/// A `cli` item, as the cli adapter would make it.
fn cli(key: &str, body: &str) -> InboxItem {
    item("cli", key, body)
}

fn item(source: &str, key: &str, body: &str) -> InboxItem {
    InboxItem {
        source: Source::new(source),
        sender: None,
        sent_at: FakeClock::START,
        dedupe_key: key.into(),
        body: body.into(),
        meta: json!({}),
        ambient: false,
    }
}
