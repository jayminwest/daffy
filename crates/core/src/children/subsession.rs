//! A subsession's own log (`core/children.md`, "Subsession"): the events
//! that open it, and what its end reports to its parent.

use std::collections::BTreeSet;

use serde_json::{Value as Json, json};

use super::{End, Seed, Spawn, role_block};
use crate::context::FORK_SOURCE;
use crate::definition::{self, FieldError};
use crate::log::payloads::{
    ChangeCause, InboxItem, Outcome as StepOutcome, StepOutput, StopReason, SubsessionSeeded,
    WakeDecided, WakeVerdict,
};
use crate::log::{EventKind, NewEvent, Source, Store, Tx};
use crate::{Hash, Seq, state};

/// The source of a subsession's task: the `parent` family (`core/inbox.md`).
const PARENT: &str = "parent";

/// The dedupe key of the task, a subsession's only item.
const TASK: &str = "task";

/// The definition text a subsession runs on (`agentd/definition.md`,
/// "Subsession"): the parent's `text` at the start step, with the spawn's
/// `tools`, model (`spawn.model`) and reasoning level (`spawn.reasoning`) on
/// the parent's upstream for that model
/// (`Definition::upstream_for`), `workdir` as its `tools.workdir` when
/// it has a worktree, no channel (it reports through its result), the
/// `compaction.models` windows of the models it runs on
/// (`core/compaction.md`, "Model windows"), so its thresholds scale under
/// its own model's window, and the role block after the parent's identity,
/// so a compaction keeps the task (A15).
///
/// # Errors
///
/// The [`FieldError`]s of `text`, or of the text made from it.
pub fn definition(
    text: &str,
    spawn: &Spawn<'_>,
    tools: &[String],
    workdir: Option<&str>,
) -> Result<String, Vec<FieldError>> {
    let parent = definition::parse(text)?;
    let mut table: toml::Table = text.parse().map_err(|e| vec![FieldError::toml(text, &e)])?;
    let role = role_block(spawn, parent.children.result_max);
    let list =
        |names: &[String]| toml::Value::Array(names.iter().cloned().map(Into::into).collect());
    table.insert("identity".into(), format!("{}\n\n{role}", parent.identity).into());
    table.insert("model".into(), spawn.model.into());
    // The spawn's level, when it sets one: the seed's, so the child's first
    // request is the one its definition renders and its first step does not
    // compact.
    if let Some(level) = spawn.reasoning {
        table.insert("reasoning".into(), level.as_str().into());
    }
    let mut p = section(&mut table, "provider");
    p.insert("upstream".into(), parent.upstream_for(spawn.model).into());
    table.insert("provider".into(), p.into());
    let mut t = section(&mut table, "tools");
    t.insert("enabled".into(), list(tools));
    if let Some(dir) = workdir {
        t.insert("workdir".into(), dir.into());
    }
    table.insert("tools".into(), t.into());
    let mut c = section(&mut table, "channels");
    c.insert("enabled".into(), list(&[]));
    table.insert("channels".into(), c.into());
    windows(&mut table, spawn.model);
    let out = table.to_string();
    definition::parse(&out)?;
    Ok(out)
}

/// Keeps the `compaction.models` windows of the models the child runs on:
/// its own `model`, and its `children.models`. The parent's window for its
/// own model is not the child's to declare (`compaction.models` names only
/// the definition's model and its children's).
fn windows(table: &mut toml::Table, model: &str) {
    let mut allowed = vec![model.to_owned()];
    let listed =
        table.get("children").and_then(|c| c.get("models")).and_then(toml::Value::as_array);
    for m in listed.into_iter().flatten().filter_map(toml::Value::as_str) {
        allowed.push(m.to_owned());
    }
    let Some(toml::Value::Table(compaction)) = table.get_mut("compaction") else { return };
    let Some(toml::Value::Table(known)) = compaction.get_mut("models") else { return };
    let mut kept = toml::Table::new();
    for (m, w) in known.iter() {
        if allowed.contains(m) {
            kept.insert(m.clone(), w.clone());
        }
    }
    *known = kept;
}

/// The table `name` of `table`, taken out of it (a new one when it has none).
fn section(table: &mut toml::Table, name: &str) -> toml::Table {
    match table.remove(name) {
        Some(toml::Value::Table(t)) => t,
        _ => toml::Table::new(),
    }
}

/// Opens the log of the subsession of `spawn` in `tx`, on a DB that
/// `Store::create_child` just made:
///
/// 1. `subsession_seeded` with the blob of `seed`: its head until its
///    first compaction (`core/context.md`).
/// 2. An empty `state_changed`: a subsession has no `state.md`, so the
///    state block of a context after its compaction is the empty one.
/// 3. The task, its only inbox item (source `parent`, from the parent's
///    path), which wakes it.
///
/// Returns the seq of `subsession_seeded`.
///
/// # Errors
///
/// Log failures.
pub fn open(tx: &mut Tx<'_>, spawn: &Spawn<'_>, seed: &Seed) -> crate::log::Result<Seq> {
    let prefix = tx.put_blob(&seed.blob())?;
    let seeded = SubsessionSeeded {
        parent: spawn.parent.to_owned(),
        step_id: spawn.step_id,
        task: spawn.task.to_owned(),
        prefix,
    };
    let head = tx.append(NewEvent::new(EventKind::SubsessionSeeded(seeded)))?;
    let empty = state::changed(tx.db(), Hash::of(b""), String::new(), ChangeCause::External)?;
    tx.append(NewEvent::new(EventKind::StateChanged(empty)))?;
    let item = InboxItem {
        source: Source::new(PARENT),
        sender: Some(spawn.parent.to_owned()),
        sent_at: tx.now(),
        dedupe_key: TASK.to_owned(),
        body: spawn.task.to_owned(),
        meta: json!({ "step_id": spawn.step_id.get() }),
        ambient: false,
    };
    let source = item.source.clone();
    let seq = tx.append(NewEvent::new(EventKind::InboxReceived(item)).source(source))?;
    let reason = "the task of a subsession".to_owned();
    let decided = WakeDecided { item: seq, verdict: WakeVerdict::Wake, reason };
    tx.append(NewEvent::new(EventKind::WakeDecided(decided)))?;
    Ok(head)
}

/// What a subsession's log holds when it ends: the parts of its
/// [`Outcome`](super::Outcome) that the log gives.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Summary {
    /// Its own steps (not a compaction fork's).
    pub steps: u32,
    /// `usage.cost` of every model step, a fork's too.
    pub cost_micros: u64,
    /// The step id of the last step that completed (not a fork's).
    pub last_step: Option<Seq>,
    /// The text of its last `Ok` model step, and that step's id.
    pub result: Option<(String, Seq)>,
    /// The id of its last `Ok` model step when that step stopped at the
    /// model's own `refusal` with no text and no tool call: its turn ended
    /// with nothing sent (`core/provider.md`, "Stop reasons").
    pub refused: Option<Seq>,
}

impl Summary {
    /// The summary of `store`, a subsession's log.
    ///
    /// # Errors
    ///
    /// Log failures.
    pub fn of(store: &Store) -> crate::log::Result<Self> {
        let mut out = Self::default();
        let mut steps = BTreeSet::new();
        for e in store.read(..)? {
            let own = !e.source.as_str().starts_with(FORK_SOURCE);
            match &e.kind {
                EventKind::StepStarted(_) if own => {
                    steps.extend(e.step_id);
                }
                EventKind::StepCompleted(c) => {
                    if let StepOutput::Model(r) = &c.output {
                        let micros = r.usage.cost.map_or(0, crate::proxy::micros);
                        out.cost_micros += u64::try_from(micros).unwrap_or(0);
                        if own && c.outcome == StepOutcome::Ok {
                            let shown = text(&r.content);
                            let silent = r.stop_reason == StopReason::Refusal
                                && shown.is_empty()
                                && !tool_calls(&r.content);
                            out.refused = if silent { e.step_id } else { None };
                            out.result = e.step_id.map(|id| (shown, id));
                        }
                    }
                    if own {
                        out.last_step = e.step_id.or(out.last_step);
                    }
                }
                _ => {}
            }
        }
        out.steps = u32::try_from(steps.len()).unwrap_or(u32::MAX);
        Ok(out)
    }

    /// Its first `GoIdle`: the result is the text of its last model step
    /// (step 0 when it has none). A last step that stopped at `refusal`
    /// with nothing sent fails instead (`core/provider.md`, "Stop reasons").
    #[must_use]
    pub fn done(&self) -> End {
        if let Some(step) = self.refused {
            return self.failed(&format!("the model refused at step {step} and sent nothing"));
        }
        let (result, step) = self.result.clone().unwrap_or((String::new(), Seq(0)));
        End::Done { result, step }
    }

    /// A pause by `Agentd`, or a refusal, with its reason.
    #[must_use]
    pub fn failed(&self, reason: &str) -> End {
        End::Failed { reason: reason.to_owned(), last_step: self.last_step }
    }
}

/// The content blocks of a model response.
fn blocks(content: &Json) -> &[Json] {
    match content {
        Json::Array(a) => a.as_slice(),
        other => std::slice::from_ref(other),
    }
}

/// The text blocks of a model response, one per line.
fn text(content: &Json) -> String {
    let texts: Vec<&str> = blocks(content)
        .iter()
        .filter(|b| b.get("type").and_then(Json::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Json::as_str))
        .collect();
    texts.join("\n")
}

/// Whether a model response has a `tool_use` block.
fn tool_calls(content: &Json) -> bool {
    blocks(content).iter().any(|b| b.get("type").and_then(Json::as_str) == Some("tool_use"))
}
