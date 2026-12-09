//! Tests for `agentd/channels/cli.md`. Each agent is a real SQLite log, a
//! real socket in a temp dir and a real tokio runtime; the client is a plain
//! blocking socket, as `daffy` is. Every time in the log is fake.

mod contract;
mod follow;
mod ops;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use daffy_core::channels::{Channel, InboxHandle, StoreInbox};
use daffy_core::control::WireEvent;
use daffy_core::definition::{self, Definition};
use daffy_core::hooks::{Hooks, Sink};
use daffy_core::inbox::Inbox;
use daffy_core::log::payloads::{
    EffectPolicy, Outcome, OutputBody, StepCompleted, StepKind, StepOutput, StepStarted, ToolCall,
    ToolOutput,
};
use daffy_core::log::{Event, EventKind, NewEvent, Outputs, StepLink, Store};
use daffy_core::timefmt::Zone;
use daffy_core::{FakeClock, Seq, Timestamp};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{CliChannel, Config, StoreControl};

pub(super) fn definition(extra: &str) -> Definition {
    let text = format!(
        "name = \"pm\"\nrole = \"r\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"anthropic\"\n{extra}\n"
    );
    definition::parse(&text).unwrap_or_else(|e| panic!("{}", definition::render(&e)))
}

/// One agent with its `cli` channel started.
pub(super) struct Agent {
    pub rt: tokio::runtime::Runtime,
    pub dir: TempDir,
    pub clock: Arc<FakeClock>,
    pub store: Arc<Mutex<Store>>,
    pub def: Definition,
    pub channel: Arc<CliChannel>,
}

impl Agent {
    pub fn new() -> Self {
        Self::with("", |_| {})
    }

    /// An agent whose definition adds `extra` and whose config `tweak` changes.
    pub fn with(extra: &str, tweak: impl FnOnce(&mut Config)) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::new(Timestamp(1_761_400_000_000)));
        let store = Store::create(&dir.path().join("agent.db"), "pm", clock.clone()).unwrap();
        let store = Arc::new(Mutex::new(store));
        let def = definition(extra);
        let mut config = Config::of(dir.path(), "0.0.0 (test)", nix::unistd::getuid().as_raw());
        config.poll = Duration::from_millis(5);
        tweak(&mut config);
        let channel = Arc::new(Self::channel(&rt, &config, &store, &def, &clock));
        let agent = Self { rt, dir, clock, store, def, channel };
        agent.channel.start(agent.handle()).unwrap();
        agent
    }

    fn channel(
        rt: &tokio::runtime::Runtime,
        config: &Config,
        store: &Arc<Mutex<Store>>,
        def: &Definition,
        clock: &Arc<FakeClock>,
    ) -> CliChannel {
        let control = Arc::new(StoreControl {
            store: store.clone(),
            zone: Zone::utc(),
            prefix: None,
            requested: Arc::default(),
            clock: clock.clone(),
        });
        CliChannel::new(config.clone(), def, control, clock.clone(), rt.handle().clone())
    }

    /// A new channel over the same socket path and log, as after a restart.
    pub fn restart(&mut self) {
        self.channel.stop();
        let config = self.channel.config.clone();
        self.channel =
            Arc::new(Self::channel(&self.rt, &config, &self.store, &self.def, &self.clock));
        self.channel.start(self.handle()).unwrap();
    }

    pub fn handle(&self) -> Arc<dyn InboxHandle> {
        let sink: Sink = Arc::new(|_: &str| {});
        let path = self.dir.path().to_owned();
        let hooks = Hooks::new(&self.def.hooks, "pm", path.clone(), path, self.clock.clone(), sink);
        let mut inbox = Inbox::new(Outputs::new(self.dir.path()));
        inbox.open();
        Arc::new(StoreInbox { store: self.store.clone(), inbox, def: self.def.clone(), hooks })
    }

    pub fn socket(&self) -> PathBuf {
        self.channel.config.socket.clone()
    }

    pub fn connect(&self) -> UnixStream {
        let s = UnixStream::connect(self.socket()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s
    }

    /// One request, one answer line.
    pub fn request(&self, req: &Value) -> Value {
        let mut s = self.connect();
        writeln!(s, "{req}").unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
    }

    /// Every event after `since` that `follow` streams before it ends.
    pub fn follow(&self, since: u64, kinds: Option<&[&str]>) -> Vec<WireEvent> {
        let mut req = json!({"op": "follow", "since": since, "wait": false});
        if let Some(k) = kinds {
            req["kinds"] = json!(k);
        }
        let mut s = self.connect();
        writeln!(s, "{req}").unwrap();
        BufReader::new(s).lines().map(|l| serde_json::from_str(&l.unwrap()).unwrap()).collect()
    }

    pub fn events(&self) -> Vec<Event> {
        self.store.lock().unwrap().read(..).unwrap()
    }

    pub fn kinds(&self) -> Vec<&'static str> {
        self.events().iter().map(|e| e.kind.name()).collect()
    }

    pub fn append(&self, kind: EventKind) -> Seq {
        self.store.lock().unwrap().append(NewEvent::new(kind)).unwrap()
    }
}

/// What the step runner logs for a `send` step: `step_started` with the
/// input, then `step_completed` with `outcome` and the tool's output.
pub(super) fn send_step(store: &Mutex<Store>, input: Value, output: &str) -> Seq {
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
    id
}
