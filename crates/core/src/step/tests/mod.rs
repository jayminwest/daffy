//! Tests for `core/step.md` against a real store, real hook scripts and
//! scripted providers. Waits move a `FakeClock`; nothing waits on wall time.

mod background;
mod model;
mod recover;
mod tool;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{FakeSleep, Ran, Runner, StepsTable, ToolRequest};
use crate::background::{FakeUnits, Jobs};
use crate::definition::{self, Definition};
use crate::hooks::Hooks;
use crate::log::payloads::{
    EffectPolicy, OutputBody, Response, StepOutput, StopReason, ToolCall, ToolOutput, Usage,
};
use crate::log::{Event, EventKind, Outputs, Source, Store};
use crate::provider::{CacheTtl, Faux, Message, Provider, Request, Role, System};
use crate::timefmt::Zone;
use crate::tools::{
    EffectPolicy as Policy, Enabled, Output, PlainFiles, Registry, StepCtx, Tool, ToolDef,
    ToolError, ToolUser,
};
use crate::{FakeClock, Seq};

/// A tool that counts its runs and echoes `input.text`, or fails when
/// `input.fail` is set.
struct Echo {
    name: &'static str,
    policy: Policy,
    runs: Arc<AtomicU32>,
}

impl Tool for Echo {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: self.name.into(),
            description: "echo".into(),
            input_schema: json!({
                "type": "object",
                "properties": {"text": {"type": "string"}, "fail": {"type": "boolean"}},
                "required": ["text"]
            }),
            policy: self.policy,
            background: false,
        }
    }

    fn run(&self, input: &Value, _ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let text = input["text"].as_str().unwrap_or_default().to_owned();
        if input["fail"].as_bool() == Some(true) {
            return Err(ToolError(format!("failed: {text}")));
        }
        Ok(Output::text(text))
    }
}

/// A tool that reports whether its own `step_started` is committed, read
/// through a second connection to the DB.
struct Peek {
    db: PathBuf,
}

impl Tool for Peek {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "peek".into(),
            description: "peek".into(),
            input_schema: json!({"type": "object"}),
            policy: Policy::Rerun,
            background: false,
        }
    }

    fn run(&self, _input: &Value, ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        let store = Store::open(&self.db, Arc::new(FakeClock::default()))
            .map_err(|e| ToolError(e.to_string()))?;
        let seen = store.read(ctx.step_id..=ctx.step_id).map_err(|e| ToolError(e.to_string()))?;
        let committed = matches!(seen.first().map(|e| &e.kind), Some(EventKind::StepStarted(_)));
        Ok(Output::text(format!("committed={committed}")))
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    store: Mutex<Store>,
    clock: Arc<FakeClock>,
    def: Definition,
    registry: Registry,
    enabled: Enabled,
    hooks: Hooks,
    outputs: Outputs,
    zone: Zone,
    sleep: FakeSleep,
    lines: Arc<Mutex<Vec<String>>>,
    /// The units of `bash`'s background jobs, under `data/bg/`.
    units: Arc<FakeUnits>,
    /// Runs of `echo` (Rerun) and `surface` (Surface).
    echo_runs: Arc<AtomicU32>,
    surface_runs: Arc<AtomicU32>,
}

impl Fixture {
    fn new() -> Self {
        Self::with("")
    }

    /// A fixture whose definition adds `extra` TOML (hooks, limits).
    fn with(extra: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for d in ["work", "data"] {
            std::fs::create_dir(dir.path().join(d)).unwrap();
        }
        let clock = Arc::new(FakeClock::default());
        let db = dir.path().join("data/agent.db");
        let mut store = Store::create(&db, "pm", clock.clone()).unwrap();
        store.add_projection(Box::new(StepsTable));
        let text = format!(
            "name = \"pm\"\nrole = \"r\"\nidentity = \"i\"\nmodel = \"m\"\ntimezone = \"UTC\"\n\
             [provider]\nupstream = \"anthropic\"\n[operator]\naddress = \"cli\"\n\
             [tools]\nworkdir = \"{}\"\nenabled = [\"echo\", \"surface\", \"peek\", \"read\", \"write\", \"edit\", \"bash\"]\n{extra}\n",
            dir.path().join("work").display()
        );
        let def = definition::parse(&text).unwrap_or_else(|e| panic!("{}", definition::render(&e)));
        let (echo_runs, surface_runs) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let units = Arc::new(FakeUnits::default());
        let jobs = Jobs::new(units.clone(), &dir.path().join("data"), None, ToolUser::Agentd);
        let mut registry = Registry::builtin(&def.tools, ToolUser::Agentd, Some(jobs));
        let echo = Echo { name: "echo", policy: Policy::Rerun, runs: echo_runs.clone() };
        let surface = Echo { name: "surface", policy: Policy::Surface, runs: surface_runs.clone() };
        registry.add(Box::new(echo)).unwrap();
        registry.add(Box::new(surface)).unwrap();
        registry.add(Box::new(Peek { db })).unwrap();
        let lines: Arc<Mutex<Vec<String>>> = Arc::default();
        let sink = lines.clone();
        let hooks = Hooks::new(
            &def.hooks,
            &def.name,
            dir.path().join("work"),
            dir.path().to_path_buf(),
            clock.clone(),
            Arc::new(move |l: &str| sink.lock().unwrap().push(l.to_owned())),
        );
        Self {
            enabled: Enabled::new(&def.tools.enabled),
            outputs: Outputs::new(&dir.path().join("data")),
            sleep: FakeSleep::new(clock.clone()),
            zone: Zone::utc(),
            dir,
            store: Mutex::new(store),
            clock,
            def,
            registry,
            hooks,
            lines,
            units,
            echo_runs,
            surface_runs,
        }
    }

    /// The text of `work/<name>`, or empty.
    fn work(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join("work").join(name)).unwrap_or_default()
    }

    /// A runner over this fixture with `provider`.
    fn runner<'a>(
        &'a mut self,
        provider: &'a dyn Provider,
        stderr: &'a (dyn Fn(&str) + Sync),
    ) -> Runner<'a> {
        Runner {
            store: &self.store,
            def: &self.def,
            registry: &self.registry,
            enabled: &self.enabled,
            hooks: &self.hooks,
            files: &PlainFiles,
            outputs: &self.outputs,
            clock: self.clock.as_ref(),
            zone: &self.zone,
            provider,
            sleep: &self.sleep,
            source: Source::agentd(),
            stderr,
        }
    }

    /// Runs tool calls with a provider that is never called.
    fn tools(&mut self, calls: &[ToolRequest]) -> Vec<Ran> {
        let faux = Faux::new([]);
        let lines = self.lines.clone();
        let sink = move |l: &str| lines.lock().unwrap().push(l.to_owned());
        self.runner(&faux, &sink).run_parallel(calls).unwrap()
    }

    /// Runs tool calls; the error of a step that could not commit.
    fn try_tools(&mut self, calls: &[ToolRequest]) -> crate::log::Result<Vec<Ran>> {
        let faux = Faux::new([]);
        let sink = |_: &str| {};
        self.runner(&faux, &sink).run_parallel(calls)
    }

    fn tool(&mut self, call: &ToolRequest) -> Ran {
        self.tools(std::slice::from_ref(call)).remove(0)
    }

    /// `recover()` with a provider that gives `script`; a model step reruns
    /// with [`request`].
    fn recover(
        &mut self,
        down: std::time::Duration,
        script: Vec<Result<Response, crate::provider::ProviderError>>,
    ) -> super::Recovered {
        self.try_recover(down, script).unwrap()
    }

    fn try_recover(
        &mut self,
        down: std::time::Duration,
        script: Vec<Result<Response, crate::provider::ProviderError>>,
    ) -> Result<super::Recovered, super::RecoverError> {
        let faux = Faux::new(script);
        let lines = self.lines.clone();
        let sink = move |l: &str| lines.lock().unwrap().push(l.to_owned());
        let remodel = |_: &Store, _: &crate::log::Source| {
            Ok(super::Remodel { request: request(), tokens: 10, turn_steps: 1 })
        };
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(self.runner(&faux, &sink).recover(down, &remodel))
    }

    /// The `step_completed` of `step_id`, as a [`Ran`].
    fn completed(&self, step_id: Seq) -> Ran {
        let all: Vec<_> = self
            .events()
            .into_iter()
            .filter_map(|e| match e.kind {
                EventKind::StepCompleted(c) if e.step_id == Some(step_id) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(all.len(), 1, "step {step_id} has {} step_completed", all.len());
        Ran { step_id, completed: all.into_iter().next().unwrap() }
    }

    /// The attempt of each `step_started` of `step_id`, in order.
    fn attempts(&self, step_id: Seq) -> Vec<u32> {
        self.events()
            .into_iter()
            .filter_map(|e| match e.kind {
                EventKind::StepStarted(s) if e.step_id == Some(step_id) => Some(s.attempt),
                _ => None,
            })
            .collect()
    }

    /// The writer, locked.
    fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap()
    }

    /// Every event of the log.
    fn events(&self) -> Vec<Event> {
        self.store().read(..).unwrap()
    }

    /// The kind names of every event, in order.
    fn kinds(&self) -> Vec<&'static str> {
        self.events().iter().map(|e| e.kind.name()).collect()
    }

    /// Lines written to the stderr sink.
    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

/// A call of `name` with `input`, answering `tool_use_id` of model step 1.
fn call(name: &str, input: Value, tool_use_id: &str) -> ToolRequest {
    ToolRequest {
        name: name.into(),
        input,
        call: ToolCall { model_step: Seq(1), tool_use_id: tool_use_id.into() },
    }
}

fn echo(text: &str) -> ToolRequest {
    call("echo", json!({"text": text}), "toolu_1")
}

/// The tool output of a completed step.
fn tool_output(ran: &Ran) -> &ToolOutput {
    match &ran.completed.output {
        StepOutput::Tool(o) => o,
        other => panic!("not a tool output: {other:?}"),
    }
}

/// The text of a tool output stored in the event.
fn shown(ran: &Ran) -> &str {
    match &tool_output(ran).body {
        OutputBody::Text { text } | OutputBody::Image { text, .. } => text,
        OutputBody::Blob { .. } => panic!("a blob"),
    }
}

/// A one-message request.
fn request() -> Request {
    Request {
        model: "m".into(),
        upstream: None,
        max_tokens: 100,
        thinking: Value::Null,
        reasoning: None,
        system: System::new("i".into(), "s".into(), "h".into()),
        tools: serde_json::value::RawValue::from_string("[]".into()).unwrap(),
        messages: vec![Message {
            role: Role::User,
            content: vec![json!({"type": "text", "text": "hi"})],
        }],
        cache_ttl: CacheTtl::OneHour,
    }
}

fn response() -> Response {
    Response {
        id: "msg_1".into(),
        content: json!([{"type": "text", "text": "done"}]),
        stop_reason: StopReason::EndTurn,
        usage: Usage::default(),
        upstream: None,
    }
}

#[test]
fn steps_projection_tracks_in_flight_steps_and_matches_a_rebuild() {
    let mut fx = Fixture::new();
    fx.tool(&echo("a"));
    assert_eq!(super::in_flight(&fx.store()).unwrap(), Vec::new());
    assert!(fx.store().projections_match_rebuild().unwrap());
}
