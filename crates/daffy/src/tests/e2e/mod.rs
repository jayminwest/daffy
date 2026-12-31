//! End-to-end tests: the real agentd loop over a real data directory, the
//! real `daffy` CLI over the control socket, and model responses from
//! recorded fixtures. One file per behaviour.
//!
//! Each test that calls the model has a fixture directory under
//! `crates/daffy/fixtures/<scenario>/`. The gate replays it with
//! `provider::Replay`: no network. To record again against `OpenRouter`,
//! copy `.env.example` to `.env` with your key, in the root of the
//! checkout you run from: `.env` is not tracked, so a git worktree has
//! none until you copy one in. Then:
//!
//! ```text
//! set -a; . ./.env; set +a
//! DAFFY_RECORD=1 cargo test -p daffy e2e:: -- --test-threads=1
//! ```
//!
//! Then check that no fixture holds the key, and commit the fixtures.
//!
//! A test whose fixtures are not recorded yet is `#[ignore]`d with that
//! reason: record it with `-- --ignored` added, replay it once, then drop
//! its `#[ignore]`.

mod batched_delivery;
mod changed_while_down;
mod children;
mod cli_reply;
mod compaction_quiz;
mod compaction_quiz_model_switch;
mod cut_tool_use;
mod emergency_compaction;
mod envelope_escaping;
mod hook_blocks_bash;
mod inbox_dedupe;
mod missing_db;
mod pm;
mod pm_assign;
mod pm_nightly;
mod proc_budget;
mod proc_redo;
mod proc_run;
mod quiz;
mod restart_after_compaction;
mod send_recovery;
mod subagent_depth;
mod subagent_subset;
mod subsession_depth;
mod subsession_fork;
mod subsession_parallel;
mod subsession_subset;
mod timer_wake;
mod tool_enabled_midrun;
mod write_file;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agentd::agent::{Agent, Model, Tick};
use agentd::definition::Env;
use agentd::exit::CONFLICT;
use agentd::machine_auth::cli::MachineArgs;
use agentd::startup::{Options, start};
use daffy_core::FakeClock;
use daffy_core::background::{FakeUnits, Units};
use daffy_core::log::{Event, EventKind};
use daffy_core::provider::{
    ApiKey, CallFuture, Faux, KEY_VAR, OpenRouter, Provider, ProviderError, Record, Replay,
    Request, Response, StopReason, Usage,
};
use daffy_core::step::FakeSleep;
use daffy_core::tools::ToolUser;
use daffy_core::{Clock, Seq, definition};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::runtime::Handle;

use super::Run;

/// The model and upstream of every recording.
const MODEL: &str = "model = \"anthropic/claude-haiku-4.5\"\n\
                     provider.upstream = \"amazon-bedrock\"\n";

/// The definition of every acceptance agent, before its tools and the
/// test's own lines.
const BASE: &str = "name = \"e2e\"\n\
                    identity = \"You are an agent in an acceptance test. Do what the operator \
                    asks with the fewest tool calls, then end your turn. Keep replies short.\"\n";

/// `tools.enabled` of every acceptance agent unless the test gives its own.
pub(super) const TOOLS: &str = "tools.enabled = [\"read\", \"write\", \"edit\", \"bash\", \
                                \"send\", \"set_timer\", \"list_timers\", \"cancel_timer\"]\n";

/// One agent made by `agentd init`, started with a fixture provider.
pub(super) struct Scenario {
    pub rt: tokio::runtime::Runtime,
    /// Canonical, so a path that a tool resolves is the same text as `$ROOT`.
    pub root: PathBuf,
    pub clock: Arc<FakeClock>,
    pub agent: Option<Agent>,
    /// The units of `spawn_subsession`; `None`: a host with none.
    pub units: Option<Arc<FakeUnits>>,
    _dir: TempDir,
}

impl Scenario {
    /// An agent whose definition is [`BASE`], [`TOOLS`], [`MODEL`] and
    /// `extra`, with the fixtures of `test`.
    pub fn new(test: &str, extra: &str) -> Self {
        Self::wrapped(test, extra, |p, _| p)
    }

    /// As [`Scenario::new`]; `wrap` gets the provider and the data directory.
    pub fn wrapped(
        test: &str,
        extra: &str,
        wrap: impl FnOnce(Arc<dyn Provider>, &Path) -> Arc<dyn Provider>,
    ) -> Self {
        Self::build(TOOLS, extra, |def, root| wrap(fixture(test, def.provider, root), root))
    }

    /// An agent whose definition is [`BASE`], [`TOOLS`], [`MODEL`] and
    /// `extra`, whose model gives `script` in order: no fixture, no network.
    pub fn scripted(extra: &str, script: Vec<Result<Response, ProviderError>>) -> Self {
        Self::build(TOOLS, extra, |_, _| Arc::new(Faux::new(script)))
    }

    /// An agent whose definition is [`BASE`], `tools`, [`MODEL`] and `extra`;
    /// `provider` gets the parsed definition and the data directory.
    pub fn build(
        tools: &str,
        extra: &str,
        provider: impl FnOnce(definition::Definition, &Path) -> Arc<dyn Provider>,
    ) -> Self {
        Self::defined(&format!("{BASE}{tools}{MODEL}{extra}"), provider)
    }

    /// An agent whose whole definition is `def_text`; `provider` gets the
    /// parsed definition and the data directory.
    pub fn defined(
        def_text: &str,
        provider: impl FnOnce(definition::Definition, &Path) -> Arc<dyn Provider>,
    ) -> Self {
        Self::rooted(|_| def_text.to_owned(), provider)
    }

    /// As [`Scenario::defined`]; `def_text` gets the data directory, with
    /// `home/` made, before `agentd init`.
    pub fn rooted(
        def_text: impl FnOnce(&Path) -> String,
        provider: impl FnOnce(definition::Definition, &Path) -> Arc<dyn Provider>,
    ) -> Self {
        Self::united(None, def_text, provider)
    }

    /// As [`Scenario::rooted`], on a host whose units are `units`.
    pub fn united(
        units: Option<Arc<FakeUnits>>,
        def_text: impl FnOnce(&Path) -> String,
        provider: impl FnOnce(definition::Definition, &Path) -> Arc<dyn Provider>,
    ) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("home")).unwrap();
        let def_text = def_text(&root);
        std::fs::write(root.join(agentd::definition::FILE), &def_text).unwrap();
        let clock = Arc::new(FakeClock::default());
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        let init_env = env(&root, units.clone());
        agentd::init::init(&root, &dyn_clock, &init_env).unwrap_or_else(|e| panic!("{e:?}"));
        let def =
            definition::parse(&def_text).unwrap_or_else(|e| panic!("{}", definition::render(&e)));
        let provider = provider(def, &root);
        let mut m = Self { rt, root, clock, agent: None, units, _dir: dir };
        m.start(&provider);
        m
    }

    fn options(&self, provider: Arc<dyn Provider>) -> Options {
        let dyn_clock: Arc<dyn Clock> = self.clock.clone();
        Options {
            data: self.root.clone(),
            binary: "agentd e2e".into(),
            operator_uid: nix::unistd::getuid().as_raw(),
            clock: dyn_clock,
            model: Model::Fixed(provider),
            sleep: Arc::new(FakeSleep::new(self.clock.clone())),
            stderr: Arc::new(|_: &str| {}),
            env: env(&self.root, self.units.clone()),
            fleetd: None,
            exit: Box::new(|| panic!("the stop grace ended the process")),
            disk: |_| Ok(daffy_core::log::DiskSpace { free: 1 << 40, total: 1 << 41 }),
            subsession: None,
            watch_every: Some(agentd::agent::POLL),
            machine: MachineArgs::default(),
            signer: None,
        }
    }

    /// Ends agentd as a kill would: no `agentd_stopping`.
    pub fn kill(&mut self) {
        drop(self.agent.take());
    }

    /// Starts agentd again (startup, `recover`, the files check) with a
    /// model that gives `script`.
    pub fn restart(&mut self, script: Vec<Result<Response, ProviderError>>) {
        self.start(&(Arc::new(Faux::new(script)) as Arc<dyn Provider>));
    }

    /// `start()`. A lock that `init` or an ended agentd held can stay busy
    /// for a moment while another test thread forks a process (mx-69d57e):
    /// a conflict is tried again for at most 2 s.
    fn start(&mut self, provider: &Arc<dyn Provider>) {
        self.agent = Some(self.start_with(|| self.options(provider.clone())));
    }

    /// `start()` with `options()`, tried again as [`Scenario::start`] says.
    fn start_with(&self, options: impl Fn() -> Options) -> Agent {
        for _ in 0..400 {
            match self.rt.block_on(async { start(options(), &Handle::current()) }) {
                Ok(agent) => return agent,
                Err(e) if e.code == CONFLICT || e.check.contains("control socket") => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(e) => panic!("{e:?}"),
            }
        }
        panic!("agentd did not start within 2 s");
    }

    pub fn agent(&self) -> &Agent {
        self.agent.as_ref().unwrap()
    }

    pub fn data(&self) -> &str {
        self.root.to_str().unwrap()
    }

    pub fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    /// `daffy <args> --data <root>`.
    pub fn daffy(&self, args: &[&str]) -> Run {
        let mut all = args.to_vec();
        all.extend(["--data", self.data()]);
        super::daffy(&all)
    }

    /// `daffy send <text>`; panics unless it exits 0.
    pub fn send(&self, text: &str) {
        let r = self.daffy(&["send", text]);
        assert_eq!(r.code, 0, "daffy send: {}", r.err);
    }

    /// Ticks until the loop waits; the names of the actions it ran.
    pub fn settle(&mut self) -> Vec<&'static str> {
        self.settle_within(50)
    }

    /// As [`Scenario::settle`], for at most `ticks` ticks.
    pub fn settle_within(&mut self, ticks: usize) -> Vec<&'static str> {
        settle(&self.rt, self.agent.as_mut().unwrap(), ticks)
    }

    pub fn events(&self) -> Vec<Event> {
        self.agent().store().read(..).unwrap()
    }

    /// The text of each `inbox_delivered`, in order.
    pub fn envelopes(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|e| match e.kind {
                EventKind::InboxDelivered(d) => Some(d.text),
                _ => None,
            })
            .collect()
    }

    /// Checked after every scenario: the projections equal a rebuild
    /// (spec/milestones.md M0 done-when 7).
    pub fn finish(mut self) {
        let agent = self.agent.take().unwrap();
        assert!(
            agent.store().projections_match_rebuild().unwrap(),
            "the projections differ from a rebuild"
        );
        drop(agent);
    }
}

/// Ticks `agent` on `rt` until its loop waits, for at most `ticks` ticks;
/// the names of the actions it ran.
fn settle(rt: &tokio::runtime::Runtime, agent: &mut Agent, ticks: usize) -> Vec<&'static str> {
    let mut did = Vec::new();
    for _ in 0..ticks {
        match rt.block_on(agent.tick()).unwrap() {
            Tick::Did(a) => did.push(a.name()),
            Tick::Continued => did.push("continued"),
            Tick::Wait | Tick::Stopped | Tick::Ended => return did,
        }
    }
    panic!("the loop did not settle: {did:?}")
}

/// Hooks may be owned by root or by the operator (M0-M2 on the laptop).
/// `root` is a temp dir this process made: its owner is the current uid.
pub(super) fn env(root: &Path, units: Option<Arc<FakeUnits>>) -> Env {
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata(root).unwrap().uid();
    Env {
        home: root.join("home"),
        hook_owners: vec![0, uid],
        tool_user: ToolUser::Agentd,
        units: units.map(|u| u as Arc<dyn Units>),
        codemode: agentd::codemode::Launch::Thread,
    }
}

/// `Replay` of `crates/daffy/fixtures/<scenario>`, or `Record` into it when
/// `DAFFY_RECORD` is set.
fn fixture(test: &str, cfg: definition::Provider, root: &Path) -> Arc<dyn Provider> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(test);
    if std::env::var_os("DAFFY_RECORD").is_none() {
        return Arc::new(Replay::new(cfg, dir, root));
    }
    let key = std::env::var(KEY_VAR).unwrap_or_else(|_| panic!("DAFFY_RECORD needs {KEY_VAR}"));
    let _ = std::fs::remove_dir_all(&dir);
    let live = OpenRouter::new(cfg, Some(ApiKey::new(key))).unwrap();
    Arc::new(Record::new(live, dir, root))
}

/// Keeps a copy of every request, then answers from `inner`.
pub(super) struct Capture {
    pub inner: Faux,
    pub seen: Arc<std::sync::Mutex<Vec<Request>>>,
}

impl Provider for Capture {
    fn call<'a>(&'a self, req: &'a Request, step_id: Seq, attempt: u32) -> CallFuture<'a> {
        self.seen.lock().unwrap().push(req.clone());
        self.inner.call(req, step_id, attempt)
    }
}

/// Runs `before(n)` before the model call of the `n`th model step (from 1),
/// while that step is in flight.
pub(super) struct During<F> {
    pub inner: Arc<dyn Provider>,
    pub before: F,
    pub calls: std::sync::Mutex<Option<(Seq, u64)>>,
}

impl<F: Fn(u64) + Send + Sync> Provider for During<F> {
    fn call<'a>(&'a self, req: &'a Request, step_id: Seq, attempt: u32) -> CallFuture<'a> {
        let n = {
            let mut cur = self.calls.lock().unwrap();
            let n = match *cur {
                Some((id, n)) if id == step_id => n,
                Some((_, n)) => n + 1,
                None => 1,
            };
            let first = cur.is_none_or(|(id, _)| id != step_id);
            *cur = Some((step_id, n));
            first.then_some(n)
        };
        if let Some(n) = n {
            (self.before)(n);
        }
        self.inner.call(req, step_id, attempt)
    }
}

/// A scripted response that calls one tool.
#[expect(clippy::unnecessary_wraps, reason = "a Faux script entry")]
pub(super) fn call(name: &str, input: &Value) -> Result<Response, ProviderError> {
    let content = json!([{"type": "tool_use", "id": "t1", "name": name, "input": input}]);
    Ok(Response {
        id: "msg".into(),
        content,
        stop_reason: StopReason::ToolUse,
        usage: Usage::default(),
        upstream: None,
    })
}

/// A scripted response that ends the turn.
#[expect(clippy::unnecessary_wraps, reason = "a Faux script entry")]
pub(super) fn done() -> Result<Response, ProviderError> {
    Ok(Response {
        id: "msg".into(),
        content: json!([{"type": "text", "text": "done"}]),
        stop_reason: StopReason::EndTurn,
        usage: Usage::default(),
        upstream: None,
    })
}
