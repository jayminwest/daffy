//! `spawn_subsession`, `end_child` and `list_children` (`core/children.md`,
//! "Tools"); `spawn_subagent` is [`super::spawn`]. They are in every
//! binary's tools array; their descriptions are static. A child's permit
//! refuses the ones it cannot use (`children::permit_child`).

use std::sync::{Arc, Mutex};

use daffy_core::children::subagent::{self, Subagent};
use daffy_core::children::subsession::Summary;
use daffy_core::children::{self, ChildContext, Spawn, subsession};
use daffy_core::context::ContextFn;
use daffy_core::definition::{self, Definition, Reasoning};
use daffy_core::log::payloads::{ModelId, SubagentEnded, SubsessionStarted};
use daffy_core::log::{EventKind, NewEvent, StepLink, Store};
use daffy_core::timefmt::{Zone, both};
use daffy_core::tools::{
    EffectPolicy, Output, Registry, StepCtx, Tool, ToolDef, ToolError, VerifyResult, tool_env,
};
use daffy_core::units::Usd;
use daffy_core::{Clock, Seq, Timestamp};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Started, Subsessions, has_started, items, log_of, path_of, started, summary, worktree,
};
use crate::agent::lock;
use crate::subsession::Job;

/// What the three tools reach: the subsessions (`None`: this host has no
/// units), the writer, the definition in effect with its text, and the
/// clock a subagent's new log is made with.
#[derive(Clone)]
pub struct Kit {
    pub subs: Option<Subsessions>,
    pub store: Arc<Mutex<Store>>,
    pub def: Definition,
    pub text: String,
    pub zone: Zone,
    pub clock: Arc<dyn Clock>,
    /// The parent's context function, for a fresh subsession's seed.
    pub context: Option<ContextFn>,
}

/// The refusal of a tool that starts or stops a unit on a host with none.
const NO_UNITS: &str = "needs systemd, and this host has none (macOS, or a test). \
                        Run the agent on its VM.";

/// Adds the four tools over `kit`.
///
/// # Errors
///
/// As [`Registry::add`]: a tool of the same name is already there.
pub fn add_tools(registry: &mut Registry, kit: &Kit) -> daffy_core::Result<()> {
    registry.add(Box::new(SpawnSubsession(kit.clone())))?;
    registry.add(Box::new(super::spawn::SpawnSubagent(kit.clone())))?;
    registry.add(Box::new(EndChild(kit.clone())))?;
    registry.add(Box::new(ListChildren(kit.clone())))
}

impl Kit {
    pub(super) fn subs(&self, tool: &str) -> Result<&Subsessions, ToolError> {
        self.subs.as_ref().ok_or_else(|| ToolError(format!("{tool} {NO_UNITS}")))
    }

    /// The log's agent name: the parent's path.
    pub(super) fn parent(&self) -> Result<String, ToolError> {
        lock(&self.store).agent().map(|a| a.name).map_err(|e| ToolError(e.to_string()))
    }

    /// Every subagent of the log.
    fn subagents(&self) -> Result<Vec<Subagent>, ToolError> {
        subagent::subagents(lock(&self.store).db()).map_err(|e| ToolError(e.to_string()))
    }

    /// Every `subsession_started`, and the item of each that ended.
    fn children(&self) -> Result<Vec<(Started, Option<Value>)>, ToolError> {
        let store = lock(&self.store);
        let fail = |e: daffy_core::log::LogError| ToolError(e.to_string());
        let (started, mut items) = (started(&store).map_err(fail)?, items(&store).map_err(fail)?);
        drop(store);
        Ok(started
            .into_values()
            .map(|s| {
                let meta = items.remove(&s.event.step_id).map(|i| i.meta);
                (s, meta)
            })
            .collect())
    }
}

/// `spawn_subsession`. Policy: Verify (its unit or its job file).
struct SpawnSubsession(Kit);

#[derive(Deserialize)]
struct SpawnInput {
    task: String,
    context: ChildContext,
    tools: Option<Vec<String>>,
    model: Option<String>,
    reasoning: Option<Reasoning>,
    worktree: Option<bool>,
}

fn started_text(step_id: Seq) -> String {
    format!("started subsession {step_id}")
}

impl Tool for SpawnSubsession {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "spawn_subsession".into(),
            description: "Start a subsession: a child that does one bounded task in its own \
                          context, then ends. It runs while you go on; its id is this step's \
                          id. Its result comes later as one inbox item, subsession:<step_id>, \
                          with status done, failed, ended or lost. Start several at once for \
                          independent tasks."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "The one task, whole: what to do, where, and what the result must hold."},
                    "context": {"type": "string", "enum": ["fork", "fresh"], "description": "fork: it starts from your context and your model (cheap: the cache serves it). fresh: it starts from your definition only."},
                    "tools": {"type": "array", "items": {"type": "string"}, "description": "Its tools: some of yours. Default: yours, without the ones a subsession cannot use."},
                    "model": {"type": "string", "description": "With fresh only: one of your children.models (default: the first)."},
                    "reasoning": {"type": "string", "enum": ["low", "medium", "high", "max"], "description": "With fresh only: how hard the model reasons, one of low, medium, high or max (default: your definition's). A fork keeps yours."},
                    "worktree": {"type": "boolean", "description": "true: it works in its own git worktree of tools.workdir on a new branch. false: it shares your tools.workdir. Default: children.worktree."}
                },
                "required": ["task", "context"],
                "additionalProperties": false
            }),
            policy: EffectPolicy::Verify,
            background: false,
        }
    }

    fn run(&self, input: &Value, ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        let input = SpawnInput::deserialize(input).map_err(|e| ToolError(format!("input: {e}")))?;
        let kit = &self.0;
        let subs = kit.subs("spawn_subsession")?;
        let tools = children::tools_for(&kit.def, input.tools.as_deref()).map_err(ToolError)?;
        let model = children::model_for(&kit.def, input.context, input.model.as_deref())
            .map_err(ToolError)?;
        let reasoning =
            children::reasoning_for(&kit.def, input.context, input.reasoning).map_err(ToolError)?;
        let parent = kit.parent()?;
        let path = path_of(&parent, ctx.step_id).map_err(ToolError)?;
        let unit = path.unit().ok_or_else(|| ToolError(format!("{path} has no unit")))?;
        let _starting = subs.starting();
        cap(subs, &kit.def)?;
        let worktree = if input.worktree.unwrap_or(kit.def.children.worktree) {
            let at = worktree::dir(ctx.workdir, &format!("sub-{}", ctx.step_id));
            let branch = format!("agent/{parent}/sub-{}", ctx.step_id);
            worktree::add(subs.user(), ctx.workdir, &at, &branch).map_err(ToolError)?;
            Some(at.to_string_lossy().into_owned())
        } else {
            None
        };
        let spawn = Spawn {
            parent: &parent,
            step_id: ctx.step_id,
            task: &input.task,
            context: input.context,
            model: &model,
            reasoning,
        };
        let (seed, alert) =
            children::seed(&lock(&kit.store), &kit.def, &spawn, kit.context.as_ref())
                .map_err(|e| ToolError(e.to_string()))?;
        if let Some(alert) = alert {
            // The parent's context.js failed (H9): the parent's alert.
            lock(&kit.store)
                .raise(&alert, &mut crate::stderr::Stderr)
                .map_err(|e| ToolError(e.to_string()))?;
        }
        subsession::definition(&kit.text, &spawn, &tools, worktree.as_deref())
            .map_err(|errors| ToolError(definition::render(&errors)))?;
        let event = SubsessionStarted {
            step_id: ctx.step_id,
            context: input.context,
            model: ModelId(seed.model.clone()),
            tools: tools.clone(),
            worktree: worktree.clone(),
            unit: unit.clone(),
        };
        let job = Job {
            parent,
            step_id: ctx.step_id,
            task: input.task,
            context: input.context,
            definition: kit.text.clone(),
            tools,
            worktree,
            seed,
            env: tool_env::encode(&tool_env::of_job()),
        };
        append_started(&kit.store, event).map_err(|e| ToolError(e.to_string()))?;
        subs.start(&unit, &job).map_err(|e| ToolError(format!("cannot start unit {unit}: {e}")))?;
        Ok(Output::text(started_text(ctx.step_id)))
    }

    fn verify(&self, _input: &Value, ctx: &StepCtx<'_>) -> VerifyResult {
        let Some(subs) = self.0.subs.as_ref() else { return VerifyResult::NotHappened };
        let unit = self.0.parent().ok().and_then(|p| path_of(&p, ctx.step_id).ok()?.unit());
        let Some(unit) = unit else { return VerifyResult::CannotTell };
        match subs.started(ctx.step_id, &unit) {
            Ok(true) => VerifyResult::Happened(Output::text(started_text(ctx.step_id))),
            Ok(false) => VerifyResult::NotHappened,
            Err(_) => VerifyResult::CannotTell,
        }
    }
}

/// The cap check (A21): fewer than `children.max_subsessions` run on the VM.
fn cap(subs: &Subsessions, def: &Definition) -> Result<(), ToolError> {
    let running =
        subs.on_vm().map_err(|e| ToolError(format!("cannot count the subsessions: {e}")))?;
    let max = def.children.max_subsessions;
    if u32::try_from(running.len()).unwrap_or(u32::MAX) < max {
        return Ok(());
    }
    Err(ToolError(format!(
        "{} subsessions run on this VM, and children.max_subsessions is {max}. Running: {}. \
         Wait for one to end, or end one with end_child.",
        running.len(),
        if running.is_empty() { "none".to_owned() } else { running.join(", ") }
    )))
}

/// Appends `subsession_started` for its step, once: a rerun finds it.
fn append_started(store: &Mutex<Store>, event: SubsessionStarted) -> daffy_core::log::Result<()> {
    lock(store).transaction(|tx| {
        if has_started(tx.db(), event.step_id)? {
            return Ok(());
        }
        let step = StepLink::Of(event.step_id);
        tx.append(NewEvent::new(EventKind::SubsessionStarted(event)).step(step)).map(drop)
    })
}

/// `end_child`. Policy: Rerun (a second stop finds the unit gone).
struct EndChild(Kit);

#[derive(Deserialize)]
struct EndInput {
    child: String,
    reason: String,
}

impl Tool for EndChild {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "end_child".into(),
            description: "End a child that runs: a subsession by its step id, or a subagent \
                          by its name. A subsession's item then comes with status ended and \
                          the reason; a subagent stops for good."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "child": {"type": "string", "description": "The child: a subsession's step id or a subagent's name, as list_children gives them."},
                    "reason": {"type": "string", "description": "Why it ends, for its item."}
                },
                "required": ["child", "reason"],
                "additionalProperties": false
            }),
            policy: EffectPolicy::Rerun,
            background: false,
        }
    }

    fn run(&self, input: &Value, _ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        let input = EndInput::deserialize(input).map_err(|e| ToolError(format!("input: {e}")))?;
        let kit = &self.0;
        let children = kit.children()?;
        let id: Option<Seq> = input.child.trim().parse().ok().map(Seq);
        if id.is_none() {
            return end_subagent(kit, &children, input.child.trim(), &input.reason);
        }
        let Some((s, meta)) = children.iter().find(|(s, _)| Some(s.event.step_id) == id) else {
            return Err(no_child(kit, &children, &input.child));
        };
        let id = s.event.step_id;
        if let Some(meta) = meta {
            return Ok(Output::text(format!("subsession {id} already ended ({})", status(meta))));
        }
        let subs = kit.subs("end_child")?;
        subs.end(&s.event, &input.reason)
            .map_err(|e| ToolError(format!("cannot end subsession {id}: {e}")))?;
        Ok(Output::text(format!("ended {id}")))
    }
}

/// `end_child` of subagent `name`: stops its running subsessions and its
/// unit, then appends `subagent_ended` once.
fn end_subagent(
    kit: &Kit,
    children: &[(Started, Option<Value>)],
    name: &str,
    reason: &str,
) -> Result<Output, ToolError> {
    let Some(s) = kit.subagents()?.into_iter().find(|s| s.name == name) else {
        return Err(no_child(kit, children, name));
    };
    if s.ended.is_some() {
        return Ok(Output::text(format!("subagent {name} already ended")));
    }
    let subs = kit.subs("end_child")?;
    let notes = subs
        .stop_subagent(name, reason)
        .map_err(|e| ToolError(format!("cannot end subagent {name}: {e}")))?;
    let ended = SubagentEnded { name: name.to_owned(), reason: reason.to_owned() };
    lock(&kit.store)
        .append(NewEvent::new(EventKind::SubagentEnded(ended)))
        .map_err(|e| ToolError(e.to_string()))?;
    let mut text = format!("ended {name}");
    // The subagent is ended; a subsession of it that did not stop is said,
    // so that the parent can end that one with its own `end_child`.
    if !notes.is_empty() {
        text.push('\n');
        text.push_str(&notes.join("\n"));
    }
    Ok(Output::text(text))
}

/// No child `child`: the error names the children that run.
fn no_child(kit: &Kit, children: &[(Started, Option<Value>)], child: &str) -> ToolError {
    let mut ids: Vec<String> = children
        .iter()
        .filter(|(_, m)| m.is_none())
        .map(|(s, _)| s.event.step_id.to_string())
        .collect();
    let agents = kit.subagents().unwrap_or_default();
    ids.extend(agents.into_iter().filter(|s| s.ended.is_none()).map(|s| s.name));
    let running = if ids.is_empty() { "none".to_owned() } else { ids.join(", ") };
    ToolError(format!("no child {child}. The children that run: {running}."))
}

fn status(meta: &Value) -> &str {
    meta.get("status").and_then(Value::as_str).unwrap_or("ended")
}

/// `list_children`. Policy: Rerun (reads only).
struct ListChildren(Kit);

impl Tool for ListChildren {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "list_children".into(),
            description: "List your children: one line each with its id (a subsession's \
                          step id, a subagent's name), kind, status (running, paused, done, \
                          failed, ended or lost), start time and cost."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            policy: EffectPolicy::Rerun,
            background: false,
        }
    }

    fn run(&self, _input: &Value, ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        let kit = &self.0;
        let now = ctx.clock.now();
        let mut lines: Vec<String> =
            kit.children()?.iter().map(|(s, meta)| line(kit, s, meta.as_ref(), now)).collect();
        lines.extend(kit.subagents()?.iter().map(|s| subagent_line(kit, s, now)));
        Ok(Output::text(if lines.is_empty() { "no children".into() } else { lines.join("\n") }))
    }
}

/// One child's line: `<id>  subsession  <status>  started <time>  $<cost>`.
fn line(kit: &Kit, s: &Started, meta: Option<&Value>, now: Timestamp) -> String {
    let id = s.event.step_id;
    let (status, cost) = if let Some(m) = meta {
        (status(m), m.get("cost_micros").and_then(Value::as_u64).unwrap_or(0))
    } else {
        let live = kit.subs.as_ref().and_then(|subs| summary(&subs.dir(id)));
        ("running", live.map_or(0, |l| l.cost_micros))
    };
    format!("{id}  subsession  {status}  started {}  ${}", both(s.at, now, &kit.zone), Usd(cost))
}

/// One subagent's line: `<name>  subagent  <status>  started <time>  $<cost>`,
/// its status and cost from its own log.
fn subagent_line(kit: &Kit, s: &Subagent, now: Timestamp) -> String {
    let dir = kit.subs.as_ref().map(|subs| subs.child_dir(&s.name));
    let log = dir.as_deref().and_then(|d| log_of(d).ok().flatten());
    let paused = log.as_ref().and_then(|l| daffy_core::control::paused(l).ok().flatten());
    let status = match (&s.ended, paused) {
        (Some(_), _) => "ended",
        (None, Some(_)) => "paused",
        (None, None) => "running",
    };
    let cost = log.as_ref().and_then(|l| Summary::of(l).ok()).map_or(0, |l| l.cost_micros);
    let at = both(s.started_at, now, &kit.zone);
    format!("{}  subagent  {status}  started {at}  ${}", s.name, Usd(cost))
}
