//! Tests of `start()`, `init` and the loop over a real data directory, a
//! [`FakeClock`] and scripted providers. No network, no wall-time sleep.

mod background;
mod children;
mod clean;
mod commands;
mod compaction;
mod loop_;
mod plugins;
mod proc_call;
mod procedure;
mod recovery;
mod replication;
mod startup;
mod subagents;
mod subsession;
mod sync;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use daffy_core::background::{FakeUnits, Units};
use daffy_core::channels::InboxHandle;
use daffy_core::log::payloads::InboxItem;
use daffy_core::log::{DiskSpace, Event, Source};
use daffy_core::provider::{Faux, Provider, ProviderError, Response, StopReason, Usage};
use daffy_core::step::FakeSleep;
use daffy_core::tools::ToolUser;
use daffy_core::{Clock, FakeClock};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::runtime::Handle;

use super::{Agent, Model, Tick};
use crate::definition::{Env, FILE};
use crate::exit::Exit;
use crate::startup::{Options, start};

/// A clock that notes, at each read, whether a file is at `db`: `init`
/// and `agentd subsession` read it at every commit, so it sees what a kill
/// there would leave.
pub(super) struct Watching {
    inner: Arc<dyn Clock>,
    db: PathBuf,
    seen: Mutex<Vec<bool>>,
}

impl Watching {
    fn new(inner: Arc<dyn Clock>, db: &Path) -> Arc<Self> {
        Arc::new(Self { inner, db: db.to_owned(), seen: Mutex::default() })
    }

    /// Asserts that more than `reads` reads saw no file at `db`, and none
    /// saw one.
    fn never_seen(&self, reads: usize) {
        let seen = self.seen.lock().unwrap().clone();
        assert!(seen.len() > reads, "{seen:?}");
        assert!(
            seen.iter().all(|at| !at),
            "{} was there before it was whole: {seen:?}",
            self.db.display()
        );
    }
}

impl Clock for Watching {
    fn now(&self) -> daffy_core::Timestamp {
        self.seen.lock().unwrap().push(self.db.exists());
        self.inner.now()
    }
}

/// The definition every test starts from.
const BASE: &str = "name = \"a\"\nidentity = \"you test\"\nmodel = \"m\"\n\
                    provider.upstream = \"x\"\n\
                    tools.enabled = [\"read\", \"write\", \"bash\", \"edit\"]\n";

/// A local URL that nothing listens on: the harness's Slack, so a test
/// that enables `slack` does no DNS lookup of `slack-<agent>.int.exe.xyz`.
fn closed() -> String {
    format!("http://127.0.0.1:{}", daffy_core::testing::unused_port())
}

/// A data directory with an agent made by `agentd init`.
pub(super) struct Harness {
    pub dir: TempDir,
    pub clock: Arc<FakeClock>,
    pub sleep: Arc<FakeSleep>,
    pub lines: Arc<Mutex<Vec<String>>>,
    pub exited: Arc<AtomicBool>,
    /// Notified when the exit callback runs.
    pub exit_called: Arc<tokio::sync::Notify>,
    /// Set by a test whose agent holds the lock: a conflict is expected.
    pub held: AtomicBool,
    /// The units of background jobs; `None`: agentd has none.
    pub units: Option<Arc<FakeUnits>>,
    /// `--fleetd`: the URL of a fake fleetd, or `None`.
    pub fleetd: Mutex<Option<String>>,
    /// The Slack Web API: the URL of a fake, or `None` for a closed port.
    pub slack: Mutex<Option<String>>,
}

impl Harness {
    /// An agent made from [`BASE`] plus `extra`.
    pub fn new(extra: &str) -> Self {
        Self::init(Self::bare(), extra)
    }

    /// [`Harness::new`] whose agentd starts background jobs with
    /// [`FakeUnits`].
    pub fn with_units(extra: &str) -> Self {
        let mut h = Self::bare();
        h.units = Some(Arc::default());
        Self::init(h, extra)
    }

    fn init(h: Self, extra: &str) -> Self {
        h.define(extra);
        crate::init::init(h.data(), &h.clock(), &h.env()).unwrap_or_else(|e| panic!("{e:?}"));
        h
    }

    /// A data directory with no agent and no definition.
    pub fn bare() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("home")).unwrap();
        let clock = Arc::new(FakeClock::default());
        Self {
            dir,
            sleep: Arc::new(FakeSleep::new(clock.clone())),
            clock,
            lines: Arc::default(),
            exited: Arc::default(),
            exit_called: Arc::default(),
            held: AtomicBool::new(false),
            units: None,
            fleetd: Mutex::new(None),
            slack: Mutex::new(None),
        }
    }

    pub fn data(&self) -> &Path {
        self.dir.path()
    }

    pub fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    pub fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }

    pub fn env(&self) -> Env {
        Env {
            home: self.home(),
            hook_owners: vec![0, nix::unistd::getuid().as_raw()],
            tool_user: ToolUser::Agentd,
            units: self.units.clone().map(|u| u as Arc<dyn Units>),
            codemode: crate::codemode::Launch::Thread,
        }
    }

    /// Writes `definition.toml`: [`BASE`] plus `extra`.
    pub fn define(&self, extra: &str) {
        std::fs::write(self.data().join(FILE), format!("{BASE}{extra}")).unwrap();
    }

    pub fn options(&self, provider: Arc<dyn Provider>) -> Options {
        let lines = self.lines.clone();
        let (exited, called) = (self.exited.clone(), self.exit_called.clone());
        Options {
            data: self.data().to_owned(),
            binary: "agentd test".into(),
            operator_uid: nix::unistd::getuid().as_raw(),
            clock: self.clock(),
            model: Model::Fixed(provider),
            sleep: self.sleep.clone(),
            stderr: Arc::new(move |l: &str| lines.lock().unwrap().push(l.to_owned())),
            env: self.env(),
            fleetd: self.fleetd.lock().unwrap().clone(),
            slack: Some(self.slack.lock().unwrap().clone().unwrap_or_else(closed)),
            exit: Box::new(move || {
                exited.store(true, Ordering::SeqCst);
                called.notify_one();
            }),
            disk: |_| Ok(DiskSpace { free: 1 << 40, total: 1 << 41 }),
            subsession: None,
            watch_every: None,
        }
    }

    /// `start()` with `provider`.
    ///
    /// A process that another test thread forks holds a copy of every open
    /// file until it execs, so a lock that this process just released can
    /// still be held for a moment: a conflict is tried again, for at most
    /// 2 s. A real conflict (a second start) still fails.
    pub fn try_start(&self, provider: &Arc<dyn Provider>) -> Result<Agent, Exit> {
        self.try_start_with(provider, |_| {})
    }

    /// [`Harness::try_start`] with options that `tweak` changes.
    pub fn try_start_with(
        &self,
        provider: &Arc<dyn Provider>,
        tweak: impl Fn(&mut Options),
    ) -> Result<Agent, Exit> {
        let mut tries = 0;
        loop {
            let mut o = self.options(provider.clone());
            tweak(&mut o);
            match start(o, &Handle::current()) {
                Err(e) if retry(&e) && tries < 400 && !self.holding() => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                other => return other,
            }
        }
    }

    /// Whether a test holds the lock on purpose (a second start).
    fn holding(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }

    /// `start()` with a [`Faux`] that gives `script`.
    pub fn start(&self, script: Vec<Result<Response, ProviderError>>) -> Agent {
        self.try_start(&faux(script)).unwrap_or_else(|e| panic!("{e:?}"))
    }

    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

/// A lock or control socket that a just-ended start in this process may
/// still hold for a moment (mx-69d57e).
pub(super) fn retry(e: &Exit) -> bool {
    e.code == crate::exit::CONFLICT || e.check.contains("control socket")
}

/// A [`Faux`] that gives `script`.
pub(super) fn faux(script: Vec<Result<Response, ProviderError>>) -> Arc<dyn Provider> {
    Arc::new(Faux::new(script))
}

/// Every event.
pub(super) fn events(agent: &Agent) -> Vec<Event> {
    agent.store().read(..).unwrap()
}

/// The kind names of every event after `after` events.
pub(super) fn kinds_after(agent: &Agent, after: usize) -> Vec<&'static str> {
    events(agent).iter().skip(after).map(|e| e.kind.name()).collect()
}

/// A `cli` item.
pub(super) fn item(key: &str, body: &str) -> InboxItem {
    InboxItem {
        source: Source::new("cli"),
        sender: None,
        sent_at: FakeClock::START,
        dedupe_key: key.into(),
        body: body.into(),
        meta: json!({}),
        ambient: false,
    }
}

/// Receives a `cli` item through the shared handle, as the socket does.
pub(super) fn receive(agent: &Agent, key: &str, body: &str) {
    agent.shared().receive(item(key, body)).unwrap();
}

/// A response with `content`.
#[expect(clippy::unnecessary_wraps, reason = "a Faux script entry")]
pub(super) fn reply(content: Value, stop: StopReason) -> Result<Response, ProviderError> {
    Ok(Response {
        id: "msg".into(),
        content,
        stop_reason: stop,
        usage: Usage::default(),
        upstream: None,
    })
}

/// A response that ends the turn.
pub(super) fn done() -> Result<Response, ProviderError> {
    reply(json!([{"type": "text", "text": "done"}]), StopReason::EndTurn)
}

/// A response with one `tool_use` block per `(id, name, input)`.
pub(super) fn calls(calls: &[(&str, &str, Value)]) -> Result<Response, ProviderError> {
    let blocks: Vec<Value> = calls
        .iter()
        .map(
            |(id, name, input)| json!({"type": "tool_use", "id": id, "name": name, "input": input}),
        )
        .collect();
    reply(Value::Array(blocks), StopReason::ToolUse)
}

/// Ticks until the loop waits; the names of the actions it ran.
pub(super) async fn settle(agent: &mut Agent) -> Vec<&'static str> {
    let mut did = Vec::new();
    for _ in 0..100 {
        match agent.tick().await.unwrap() {
            Tick::Did(a) => did.push(a.name()),
            Tick::Continued => did.push("continued"),
            Tick::Wait | Tick::Stopped | Tick::Ended => return did,
        }
    }
    panic!("the loop did not settle: {did:?}")
}
