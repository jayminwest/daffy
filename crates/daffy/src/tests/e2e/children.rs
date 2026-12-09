//! A parent and its children (`core/children.md`, "Subsession",
//! "Subagent"): the parent's agentd over [`FakeUnits`], and each child run
//! in this process on the data directory its unit was given, as the unit
//! runs `agentd subsession` or `agentd --parent`. systemd itself is proven
//! by the NixOS VM tests.
//!
//! Every model call replays a fixture: `<test>/parent` for the parent,
//! `<test>/child-<n>` for its `n`th subsession by step id, `<test>/<name>`
//! for its subagent `name`. The tests that use it are `e2e::subsession_*`
//! and `e2e::subagent_*`; record them all again with
//! `DAFFY_RECORD=1 cargo test -p daffy e2e::sub -- --test-threads=1`
//! (with the key, as `super` says).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentd::agent::{Agent, Model};
use daffy_core::background::{FakeUnits, UnitState, Units as _};
use daffy_core::log::payloads::{
    InboxItem, Outcome, OutputBody, StepKind, StepOutput, SubsessionStarted, ToolOutput,
};
use daffy_core::log::{Event, EventKind};
use daffy_core::provider::{CallFuture, Provider, Request};
use daffy_core::tools::ToolUser;
use daffy_core::{Clock, Seq, definition};
use tokio::sync::Barrier;

use super::{BASE, MODEL, Scenario, env, fixture, settle};

/// `tools.enabled` of every parent: the acceptance tools and the child tools.
pub(super) const TOOLS: &str = "tools.enabled = [\"read\", \"write\", \"edit\", \"bash\", \
                                \"send\", \"set_timer\", \"list_timers\", \"cancel_timer\", \
                                \"spawn_subsession\", \"end_child\", \"list_children\"]\n";

/// `tools.enabled` of a parent of subagents: the file tools, `send` and every
/// child tool, and a budget that its subagents' must be within.
pub(super) const SUBAGENT_TOOLS: &str = "tools.enabled = [\"read\", \"write\", \"edit\", \"bash\", \
                                         \"send\", \"spawn_subsession\", \"spawn_subagent\", \
                                         \"end_child\", \"list_children\"]\n\
                                         limits.daily_cost = \"5\"\n";

/// The parent's `tools.workdir` is not a git repository: its children share it.
const SHARED: &str = "children.worktree = false\n";

/// A parent whose model replays `<test>/parent`.
pub(super) struct Parent {
    pub m: Scenario,
    /// Every request of the parent's model, in order.
    pub seen: Seen,
    /// The parent's definition.
    pub def: definition::Definition,
    test: &'static str,
}

/// A subsession that ran to its end.
pub(super) struct Child {
    pub started: SubsessionStarted,
    pub agent: Agent,
    /// Every request of its model, in order.
    pub seen: Seen,
}

impl Parent {
    /// A parent with [`TOOLS`].
    pub fn new(test: &'static str) -> Self {
        Self::with(test, TOOLS)
    }

    /// A parent whose `tools.enabled` line (and any line after it) is `tools`.
    pub fn with(test: &'static str, tools: &str) -> Self {
        let seen = Seen::default();
        let mut parsed = None;
        let units = Some(Arc::new(FakeUnits::default()));
        let m = Scenario::united(
            units,
            |_| format!("{BASE}{tools}{MODEL}{SHARED}"),
            |def, root| {
                let provider = def.provider.clone();
                parsed = Some(def);
                seen.wrap(fixture(&format!("{test}/parent"), provider, root), None)
            },
        );
        Self { m, seen, def: parsed.unwrap(), test }
    }

    pub fn units(&self) -> &FakeUnits {
        self.m.units.as_ref().unwrap()
    }

    /// Whether the unit `name` runs.
    pub fn runs(&self, name: &str) -> bool {
        self.units().state(name, ToolUser::Agentd).unwrap() == UnitState::Running
    }

    /// Every `subsession_started` of the parent's log, by step id: the
    /// spawns of one turn run in parallel, and either may write first.
    pub fn started(&self) -> Vec<SubsessionStarted> {
        let mut out: Vec<SubsessionStarted> = self
            .m
            .events()
            .into_iter()
            .filter_map(|e| match e.kind {
                EventKind::SubsessionStarted(s) => Some(s),
                _ => None,
            })
            .collect();
        out.sort_by_key(|s| s.step_id);
        out
    }

    /// Runs every started subsession to its end, all at once: each one's
    /// first model call waits until every one is in its first model call.
    /// Then each unit ends, by step id, as a unit does when its process
    /// exits.
    pub fn run_children(&self) -> Vec<Child> {
        let started = self.started();
        let together = Arc::new(Barrier::new(started.len()));
        let clock: Arc<dyn Clock> = self.m.clock.clone();
        let mut agents = Vec::new();
        for (n, s) in started.iter().enumerate() {
            let dir = self.dir(s);
            let env = env(&self.m.root, self.m.units.clone());
            let prepared =
                agentd::subsession::create(&dir, &clock, &env).unwrap_or_else(|e| panic!("{e:?}"));
            let seen = Seen::default();
            let test = format!("{}/child-{}", self.test, n + 1);
            let provider = fixture(&test, self.def.provider.clone(), &self.m.root);
            let provider = seen.wrap(provider, Some(together.clone()));
            let agent = self.m.start_with(|| {
                let mut o = self.m.options(provider.clone());
                o.data.clone_from(&dir);
                o.subsession = Some(prepared.clone());
                o.model = Model::Fixed(provider.clone());
                o
            });
            agents.push((s.clone(), agent, seen));
        }
        let runs: Vec<_> = agents
            .into_iter()
            .map(|(started, mut agent, seen)| {
                self.m.rt.spawn(async move {
                    agent.run().await.unwrap();
                    Child { started, agent, seen }
                })
            })
            .collect();
        let children = self.m.rt.block_on(joined(runs));
        for c in &children {
            self.units().vanish(&c.started.unit);
        }
        children
    }

    /// The agentd of subagent `name` on `<data>/children/<name>`, as its
    /// unit runs it, with the fixtures of `<test>/<name>`.
    pub fn subagent(&self, name: &str) -> Agent {
        let dir = self.m.root.join("children").join(name);
        let test = format!("{}/{name}", self.test);
        let provider = fixture(&test, self.def.provider.clone(), &self.m.root);
        self.m.start_with(|| {
            let mut o = self.m.options(provider.clone());
            o.data.clone_from(&dir);
            o
        })
    }

    /// Ticks the agentd of a child until its loop waits.
    pub fn settle(&self, child: &mut Agent) -> Vec<&'static str> {
        settle(&self.m.rt, child, 50)
    }

    /// The data directory the unit of `s` was given.
    fn dir(&self, s: &SubsessionStarted) -> PathBuf {
        self.units().subsession(&s.unit).unwrap().data
    }

    /// The parent's `subsession` items once there are `n`: the watcher
    /// thread polls the units every second.
    pub fn items(&self, n: usize) -> Vec<InboxItem> {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let items = subsession_items(&self.m.events());
            if items.len() >= n || Instant::now() > until {
                assert_eq!(items.len(), n, "{items:?}");
                return items;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Awaits each of `runs` in order.
async fn joined(runs: Vec<tokio::task::JoinHandle<Child>>) -> Vec<Child> {
    let mut out = Vec::new();
    for run in runs {
        out.push(run.await.unwrap());
    }
    out
}

/// Every `subsession` item of `events`, in order.
fn subsession_items(events: &[Event]) -> Vec<InboxItem> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::InboxReceived(i) if i.source.family() == "subsession" => Some(i.clone()),
            _ => None,
        })
        .collect()
}

/// The outcome and output text of each tool step `name` in `events`, in
/// order.
pub(super) fn outputs(events: &[Event], name: &str) -> Vec<(Outcome, String)> {
    let mut tools = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for e in events {
        match &e.kind {
            EventKind::StepStarted(s) if matches!(&s.kind, StepKind::Tool { name: n, .. } if n == name) =>
            {
                tools.insert(e.seq);
            }
            EventKind::StepCompleted(c) if e.step_id.is_some_and(|id| tools.contains(&id)) => {
                let text = match &c.output {
                    StepOutput::Tool(ToolOutput { body: OutputBody::Text { text }, .. }) => {
                        text.clone()
                    }
                    other => format!("{other:?}"),
                };
                out.push((c.outcome, text));
            }
            _ => {}
        }
    }
    out
}

/// The kind of each step of `events`: `model`, or the tool's name.
pub(super) fn steps(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::StepStarted(s) => Some(match &s.kind {
                StepKind::Tool { name, .. } => name.clone(),
                StepKind::Model => "model".to_owned(),
            }),
            _ => None,
        })
        .collect()
}

/// Every request a model got, in order.
#[derive(Clone, Default)]
pub(super) struct Seen(Arc<Mutex<Vec<Request>>>);

impl Seen {
    pub fn get(&self) -> Vec<Request> {
        self.0.lock().unwrap().clone()
    }

    /// `inner`, keeping each request here. With `together`, the first
    /// call waits at it.
    fn wrap(&self, inner: Arc<dyn Provider>, together: Option<Arc<Barrier>>) -> Arc<dyn Provider> {
        Arc::new(Keep { inner, seen: self.clone(), together, waited: AtomicBool::new(false) })
    }
}

struct Keep {
    inner: Arc<dyn Provider>,
    seen: Seen,
    together: Option<Arc<Barrier>>,
    waited: AtomicBool,
}

impl Provider for Keep {
    fn call<'a>(&'a self, req: &'a Request, step_id: Seq, attempt: u32) -> CallFuture<'a> {
        self.seen.0.lock().unwrap().push(req.clone());
        let wait = self.together.as_ref().filter(|_| !self.waited.swap(true, Ordering::SeqCst));
        Box::pin(async move {
            if let Some(b) = wait {
                let waited = tokio::time::timeout(Duration::from_secs(60), b.wait()).await;
                waited
                    .unwrap_or_else(|_| panic!("the subsessions were not in a model call at once"));
            }
            self.inner.call(req, step_id, attempt).await
        })
    }
}
