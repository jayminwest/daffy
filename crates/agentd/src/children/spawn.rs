//! `spawn_subagent` (`core/children.md`, "Tools", "Subagent"): checks the
//! definition (A9) and the `prompt`, saves the definition in fleetd, writes
//! the subagent's files and log (the prompt is its first item, which wakes
//! it), appends `subagent_started` and starts `daffy-child@<name>`. On a
//! name that runs it saves a new version, which the subagent loads at its
//! next step boundary, and sends it the prompt, if any, over the parent
//! link. Policy: Verify (the `subagent_started` of its step).

use daffy_core::Seq;
use daffy_core::children::check_name;
use daffy_core::children::subagent::{self, Linked, Subagent};
use daffy_core::control::{Request, SOCKET};
use daffy_core::definition;
use daffy_core::log::payloads::{InboxItem, SubagentStarted};
use daffy_core::log::{EventKind, LogError, NewEvent, StepLink, Store};
use daffy_core::tools::{EffectPolicy, Output, StepCtx, Tool, ToolDef, ToolError, VerifyResult};
use serde::Deserialize;
use serde_json::{Value, json};

use super::tools::Kit;
use super::{Subsessions, worktree};
use crate::agent::lock;
use crate::channels::link::{self, LinkError};
use crate::definition::{Loaded, Source};

/// `spawn_subagent`.
pub(super) struct SpawnSubagent(pub Kit);

#[derive(Deserialize)]
struct Input {
    name: String,
    definition: String,
    state: String,
    #[serde(default)]
    prompt: Option<String>,
    worktree: Option<bool>,
}

impl Input {
    /// The prompt, when it has text.
    fn prompt(&self) -> Option<&str> {
        self.prompt.as_deref().filter(|p| !p.trim().is_empty())
    }
}

/// The refusal of a new subagent's spawn with no `prompt`.
const NO_PROMPT: &str = "prompt: a new subagent needs one: why it starts and what to do first. \
                         It comes to it as its first item, from parent, and wakes it. Nothing \
                         was started.";

fn started_text(name: &str) -> String {
    format!("started subagent {name}")
}

/// The dedupe key of the prompt's item: one per spawn step.
fn prompt_key(step_id: Seq) -> String {
    format!("spawn_subagent:{}", step_id.get())
}

impl Tool for SpawnSubagent {
    fn def(&self) -> ToolDef {
        ToolDef {
            name: "spawn_subagent".into(),
            description: "Start a subagent: a durable child agent with its own definition, \
                          log and state.md, on this VM, until you end it with end_child. It \
                          reaches you only with send to parent: its messages come as \
                          subagent:<name> items, and you reply with send to subagent:<name>. \
                          Its prompt is its first item and wakes it. On the name of one that \
                          runs, this saves a new version of its definition."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "Its name: [a-z0-9-]+, not starting with sub-. Its path is <your name>/<name>. A name is never used again once its subagent ended."},
                    "definition": {"type": "string", "description": "Its definition, TOML, within yours: identity, model (one of your children.models), tools (some of yours), limits.daily_cost (at most yours). name, operator.address, channels.enabled and provider (the upstream your children.upstreams pins its model to) are set for you."},
                    "state": {"type": "string", "description": "Its first state.md: what it is for, what it knows, what to do first."},
                    "prompt": {"type": "string", "description": "Why it starts and its first task. It comes to it as its first inbox item, from parent, and wakes it at once. Required for a new subagent. On the name of one that runs: optional, and sent to it as a parent item."},
                    "worktree": {"type": "boolean", "description": "true: it works in its own git worktree of your tools.workdir. false: it shares your tools.workdir. Default: children.worktree."}
                },
                "required": ["name", "definition", "state"],
                "additionalProperties": false
            }),
            policy: EffectPolicy::Verify,
            background: false,
        }
    }

    fn run(&self, input: &Value, ctx: &StepCtx<'_>) -> Result<Output, ToolError> {
        let input = Input::deserialize(input).map_err(|e| ToolError(format!("input: {e}")))?;
        let kit = &self.0;
        let subs = kit.subs("spawn_subagent")?;
        check_name(&input.name).map_err(|e| ToolError(e.to_string()))?;
        if input.prompt.as_ref().is_some_and(|p| p.len() > link::MAX_TEXT) {
            return Err(ToolError(format!(
                "prompt: over {} bytes. Put the details in a file and name it.",
                link::MAX_TEXT
            )));
        }
        let parent = kit.parent()?;
        let _starting = subs.starting();
        let known = subagents(&lock(&kit.store))?;
        match known.iter().find(|s| s.name == input.name) {
            Some(s) if s.ended.is_some() => Err(ToolError(format!(
                "subagent {} ended, and a name is never used again. Pick another name.",
                input.name
            ))),
            Some(_) => resave(kit, subs, &parent, &input, ctx).map(Output::text),
            None => {
                let prompt = prompt_of(kit, &input)?;
                cap(&known, kit.def.children.max_subagents)?;
                let workdir = if input.worktree.unwrap_or(kit.def.children.worktree) {
                    let at = worktree::dir(ctx.workdir, &input.name);
                    // Not agent/<parent>/<name>: its subsessions' branches,
                    // agent/<parent>/<name>/sub-<n>, could not exist beside it.
                    let branch = format!("agent/{parent}/{}/main", input.name);
                    worktree::add(subs.user(), ctx.workdir, &at, &branch).map_err(ToolError)?;
                    at
                } else {
                    // It shares yours: its own default (`~`, agentd's home)
                    // is not the tool user's to write.
                    ctx.workdir.to_owned()
                };
                let loaded = save(kit, subs, &parent, &input, &workdir.to_string_lossy())?;
                daffy_core::state::seed(&loaded.def.state.path, &input.state, subs.user())
                    .map_err(|e| ToolError(format!("cannot write its state.md: {e}")))?;
                let first = first_item(kit, &parent, &loaded, prompt, ctx.step_id)?;
                let dir = subs.child_dir(&input.name);
                crate::init::child(&dir, &loaded, &kit.clock, subs.user(), &parent, &first)
                    .map_err(|e| ToolError(format!("cannot make its log: {e}")))?;
                append_started(&kit.store, &input.name, &loaded.version, ctx.step_id)?;
                subs.start_subagent(&input.name).map_err(|e| {
                    ToolError(format!("cannot start unit {}: {e}", subagent::unit(&input.name)))
                })?;
                Ok(Output::text(started_text(&input.name)))
            }
        }
    }

    fn verify(&self, input: &Value, ctx: &StepCtx<'_>) -> VerifyResult {
        let Ok(input) = Input::deserialize(input) else { return VerifyResult::NotHappened };
        match has_started(lock(&self.0.store).db(), ctx.step_id) {
            Ok(true) => VerifyResult::Happened(Output::text(started_text(&input.name))),
            Ok(false) => VerifyResult::NotHappened,
            Err(_) => VerifyResult::CannotTell,
        }
    }
}

/// A spawn on the name of a subagent that runs: saves the new version,
/// then sends it the prompt, if any. Returns the output's text.
fn resave(
    kit: &Kit,
    subs: &Subsessions,
    parent: &str,
    input: &Input,
    ctx: &StepCtx<'_>,
) -> Result<String, ToolError> {
    let at = worktree::dir(ctx.workdir, &input.name);
    let workdir = if at.is_dir() { at.as_path() } else { ctx.workdir };
    let loaded = save(kit, subs, parent, input, &workdir.to_string_lossy())?;
    append_started(&kit.store, &input.name, &loaded.version, ctx.step_id)?;
    let saved = format!(
        "saved {} of subagent {}: it loads it at its next step boundary",
        loaded.version, input.name
    );
    let Some(prompt) = input.prompt() else { return Ok(saved) };
    Ok(match tell(subs, parent, &input.name, prompt, ctx.step_id) {
        Ok(()) => format!("{saved}; your prompt reached it as a parent item"),
        Err(e) => format!(
            "{saved}; your prompt did not reach it ({e}): send it with send to subagent:{}",
            input.name
        ),
    })
}

/// The prompt of a new subagent's spawn. With none, the definition's own
/// errors come first: they say more, and a spawn needs both fixed.
fn prompt_of<'a>(kit: &Kit, input: &'a Input) -> Result<&'a str, ToolError> {
    if let Some(prompt) = input.prompt() {
        return Ok(prompt);
    }
    subagent::definition(&input.definition, &kit.def, &input.name, None)
        .map_err(|errors| ToolError(definition::render(&errors)))?;
    Err(ToolError(NO_PROMPT.into()))
}

/// The prompt as the new subagent's first item: a `parent` item, as a
/// `send` to `subagent:<name>` gives it (`core/inbox.md`).
fn first_item(
    kit: &Kit,
    parent: &str,
    loaded: &Loaded,
    prompt: &str,
    step_id: Seq,
) -> Result<InboxItem, ToolError> {
    let key = prompt_key(step_id);
    let msg = Linked { from: parent, key: &key, step_id: step_id.get(), text: prompt };
    subagent::link_item(&loaded.def.name, &[], &msg, &loaded.def, kit.clock.now())
        .map_err(|e| ToolError(format!("cannot make its first item: {e}")))
}

/// Sends `prompt` to subagent `name` that runs, as a parent item, deduped
/// by the spawn step's key.
fn tell(
    subs: &Subsessions,
    parent: &str,
    name: &str,
    prompt: &str,
    step_id: Seq,
) -> Result<(), String> {
    let request = Request::LinkSend {
        from: parent.to_owned(),
        key: prompt_key(step_id),
        step_id: step_id.get(),
        text: prompt.to_owned(),
    };
    link::call(&subs.child_dir(name).join(SOCKET), &request).map(drop).map_err(|e| match e {
        LinkError::Down(_) => format!("subagent {name} is not running"),
        LinkError::Failed(e) => e,
    })
}

fn subagents(store: &Store) -> Result<Vec<Subagent>, ToolError> {
    subagent::subagents(store.db()).map_err(|e| ToolError(e.to_string()))
}

/// The cap check (A21): fewer than `children.max_subagents` run.
fn cap(known: &[Subagent], max: u32) -> Result<(), ToolError> {
    let running: Vec<&str> =
        known.iter().filter(|s| s.ended.is_none()).map(|s| s.name.as_str()).collect();
    if u32::try_from(running.len()).unwrap_or(u32::MAX) < max {
        return Ok(());
    }
    Err(ToolError(format!(
        "{} subagents run on this VM, and children.max_subagents is {max}. Running: {}. \
         End one with end_child, or save a new definition of one that runs.",
        running.len(),
        if running.is_empty() { "none".to_owned() } else { running.join(", ") }
    )))
}

/// The definition of the spawn, checked as agentd and fleetd check it,
/// saved in fleetd (when agentd has one), and written to the subagent's
/// `definition.toml`, with `workdir` as its `tools.workdir`.
fn save(
    kit: &Kit,
    subs: &Subsessions,
    parent: &str,
    input: &Input,
    workdir: &str,
) -> Result<Loaded, ToolError> {
    let (text, _) = subagent::definition(&input.definition, &kit.def, &input.name, Some(workdir))
        .map_err(|errors| ToolError(definition::render(&errors)))?;
    let path = format!("{parent}/{}", input.name);
    let check = |text: &str| match crate::definition::validate(text, Some(&path), subs.env()) {
        Source::Valid(l) => Ok(*l),
        Source::Invalid { errors, .. } => Err(ToolError(crate::definition::render(&errors))),
    };
    let loaded = check(&text)?;
    if loaded.def.state.path == kit.def.state.path {
        return Err(ToolError(format!(
            "state.path = {:?}: it is your own state.md. Give the subagent its own, or leave \
             state.path out.",
            loaded.def.state.path.display().to_string()
        )));
    }
    let loaded = match subs.fleetd() {
        Some(url) => {
            let saved = super::subagent::save(url, parent, &input.name, &text, subs.signer())
                .map_err(ToolError)?;
            check(&saved)?
        }
        None => loaded,
    };
    let dir = subs
        .make_child_dir(&input.name)
        .map_err(|e| ToolError(format!("cannot make the directory of {path}: {e}")))?;
    crate::agent::sync::write(&dir, &loaded.text)
        .map_err(|e| ToolError(format!("cannot write the definition of {path}: {e}")))?;
    Ok(loaded)
}

/// Appends `subagent_started` for its step, once: a rerun finds it.
fn append_started(
    store: &std::sync::Mutex<Store>,
    name: &str,
    version: &str,
    step_id: Seq,
) -> Result<(), ToolError> {
    let started = SubagentStarted { name: name.to_owned(), definition: version.to_owned() };
    lock(store)
        .transaction(|tx| {
            if has_started(tx.db(), step_id)? {
                return Ok(());
            }
            let event = NewEvent::new(EventKind::SubagentStarted(started));
            tx.append(event.step(StepLink::Of(step_id))).map(drop)
        })
        .map_err(|e| ToolError(e.to_string()))
}

/// Whether `db` has the `subagent_started` of step `step_id`.
fn has_started(db: &rusqlite::Connection, step_id: Seq) -> Result<bool, LogError> {
    let id = i64::try_from(step_id.get()).unwrap_or(i64::MAX);
    let mut stmt = db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM events WHERE kind = 'subagent_started' AND step_id = ?1)",
    )?;
    Ok(stmt.query_row([id], |r| r.get(0))?)
}
