//! Tests for `agentd/files.md`. [`Agent`] runs tool steps the way
//! `core/step.md` does: `step_started`, the effect, then `observe` and
//! `step_completed` in one transaction. `boundary` is the loop's `check`.

mod failures;
mod spec;
mod state;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use daffy_core::definition::{self, Definition};
use daffy_core::log::payloads::{
    FileChanged, Outcome, OutputBody, StateChanged, StepCompleted, StepKind, StepOutput,
    StepStarted, ToolCall, ToolOutput,
};
use daffy_core::log::{Event, EventKind, NewEvent, StepLink, Store};
use daffy_core::tools::{Bash, Files as _, Output, StepCtx, Tool, ToolError, ToolUser};
use daffy_core::{FakeClock, Seq, Timestamp};
use serde_json::Value;
use tempfile::TempDir;

use super::{Config, Tracker};

const DEF: &str = "name = \"pm\"\nrole = \"r\"\nidentity = \"i\"\nmodel = \"m\"\ntimezone = \"UTC\"\n[provider]\nupstream = \"anthropic\"\n[operator]\naddress = \"cli\"\n";

/// One agent: a work dir, its DB with the `files` projection, a tracker.
struct Agent {
    dir: TempDir,
    work: PathBuf,
    clock: Arc<FakeClock>,
    def: Definition,
    config: Config,
    store: Store,
    tracker: Tracker,
}

impl Agent {
    fn new() -> Self {
        Self::with(|_| {})
    }

    fn with(tweak: impl FnOnce(&mut Config)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let work = work.canonicalize().unwrap();
        let clock = Arc::new(FakeClock::default());
        let def = definition::parse(DEF).unwrap();
        let mut config = Config::new(&def, &work.join("state.md"), ToolUser::Agentd).unwrap();
        tweak(&mut config);
        let db = dir.path().join("agent.db");
        let store = Store::create(&db, "pm", clock.clone()).unwrap();
        let (store, tracker) = open(store, &config, &db, &clock);
        Self { dir, work, clock, def, config, store, tracker }
    }

    /// agentd stops, then starts again on the same DB.
    fn restart(self) -> Self {
        let Self { dir, work, clock, def, config, store, tracker } = self;
        drop((store, tracker));
        let db = dir.path().join("agent.db");
        let store = Store::open(&db, clock.clone()).unwrap();
        let (store, tracker) = open(store, &config, &db, &clock);
        Self { dir, work, clock, def, config, store, tracker }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.work.join(name)
    }

    fn bash(&self) -> Bash {
        Bash::new(&self.def.tools, ToolUser::Agentd, None)
    }

    /// Appends `step_started` for `tool` with `input`. Returns the step id.
    fn start(&mut self, tool: &dyn Tool, input: &Value) -> Seq {
        let def = tool.def();
        let call = ToolCall { model_step: Seq(1), tool_use_id: "toolu_1".into() };
        let started = StepStarted {
            kind: StepKind::Tool { name: def.name, call },
            input: input.clone(),
            policy: def.policy,
            attempt: 1,
        };
        let event = NewEvent::new(EventKind::StepStarted(started)).step(StepLink::This);
        self.store.append(event).unwrap()
    }

    /// Runs attempt `attempt` of step `id`, then observe and
    /// `step_completed` in one transaction.
    fn finish(
        &mut self,
        tool: &dyn Tool,
        id: Seq,
        attempt: u32,
        input: &Value,
    ) -> Result<Output, ToolError> {
        let ctx = StepCtx {
            step_id: id,
            attempt,
            workdir: &self.work,
            clock: self.clock.as_ref(),
            files: &self.tracker,
        };
        let result = tool.run(input, &ctx);
        let (outcome, text, view) = match &result {
            Ok(o) => (Outcome::Ok, o.text.clone(), o.view.clone()),
            Err(e) => (Outcome::Error, e.0.clone(), None),
        };
        let output = ToolOutput {
            body: OutputBody::Text { text },
            is_error: outcome == Outcome::Error,
            view: view.clone(),
            blocked_by: None,
        };
        let completed = StepCompleted {
            outcome,
            output: StepOutput::Tool(output),
            duration_ms: 0,
            verified: false,
        };
        let tracker = &self.tracker;
        self.store
            .transaction(|tx| {
                tracker.observe(tx, id, view.as_ref())?;
                let event = NewEvent::new(EventKind::StepCompleted(completed));
                tx.append(event.step(StepLink::Of(id)))
            })
            .unwrap();
        result
    }

    /// One tool step. Returns its id and result.
    fn step(&mut self, tool: &dyn Tool, input: &Value) -> (Seq, Result<Output, ToolError>) {
        let id = self.start(tool, input);
        (id, self.finish(tool, id, 1, input))
    }

    /// The step boundary: `check` in its own transaction.
    fn boundary(&mut self) -> Vec<PathBuf> {
        let tracker = &self.tracker;
        self.store.transaction(|tx| tracker.check(tx)).unwrap()
    }

    fn events(&self) -> Vec<Event> {
        self.store.read(..).unwrap()
    }

    fn file_changes(&self) -> Vec<(FileChanged, Option<Seq>)> {
        self.events()
            .into_iter()
            .filter_map(|e| match e.kind {
                EventKind::FileChanged(f) => Some((f, e.step_id)),
                _ => None,
            })
            .collect()
    }

    fn state_changes(&self) -> Vec<(StateChanged, Option<Seq>)> {
        self.events()
            .into_iter()
            .filter_map(|e| match e.kind {
                EventKind::StateChanged(s) => Some((s, e.step_id)),
                _ => None,
            })
            .collect()
    }

    /// The bodies of every `system` item.
    fn system_items(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|e| match e.kind {
                EventKind::InboxReceived(i) if i.source.as_str() == "system" => Some(i.body),
                _ => None,
            })
            .collect()
    }

    /// The tracked paths, from the `files` table.
    fn tracked(&self) -> Vec<PathBuf> {
        super::table::rows(self.store.db()).unwrap().into_iter().map(|r| r.path).collect()
    }

    /// Writes `text` to state.md and records it with `state::init`.
    fn init_state(&mut self, text: &str) {
        let path = self.path("state.md");
        std::fs::write(&path, text).unwrap();
        self.store.transaction(|tx| daffy_core::state::init(tx, &path, ToolUser::Agentd)).unwrap();
    }

    /// Startup step "Files": `check_startup` in its own transaction.
    fn startup(&mut self) -> Vec<PathBuf> {
        let tracker = &self.tracker;
        self.store.transaction(|tx| tracker.check_startup(tx)).unwrap()
    }

    fn assert_rebuild_matches(&mut self) {
        assert!(self.store.projections_match_rebuild().unwrap(), "invariant 5");
    }
}

fn open(mut store: Store, config: &Config, db: &Path, clock: &Arc<FakeClock>) -> (Store, Tracker) {
    let tracker = Tracker::open(config.clone(), db, clock.clone()).unwrap();
    store.add_projection(tracker.projection());
    (store, tracker)
}

/// Sets the mtime of `path` to `t`.
fn set_mtime(path: &Path, t: Timestamp) {
    let when =
        SystemTime::UNIX_EPOCH + Duration::from_millis(u64::try_from(t.as_millis()).unwrap());
    std::fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
}

/// Runs git in `dir` with a fixed identity and no signing.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}
