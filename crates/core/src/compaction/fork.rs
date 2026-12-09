//! The fork (`core/compaction.md`, `run` and `resume`): what it does next is
//! a pure function of the log ([`plan`]), so a restart continues it at the
//! same point. The loop runs each planned step with a step runner whose
//! source is [`fork_source`], then asks again.

use std::collections::BTreeSet;

use serde_json::{Value as Json, json};

use super::head::{choose_head, mid_turn, old_upstream, switched};
use super::output::{Output, check_output, prompt};
use super::trigger::{after_completion, rearm_at};
use crate::context::{self, ContextError, FORK_SOURCE, Render};
use crate::definition::Definition;
use crate::log::payloads::{
    AgentPaused, AlertRaised, ArchiveAdded, CompactionCompleted, CompactionFailed,
    CompactionReason, CompactionStarted, CompactionTokens, Outcome, PauseBy, StepKind, StepOutput,
    ToolCall,
};
use crate::log::{Event, EventKind, LogError, NewEvent, Source, Store};
use crate::provider::{Message, Request, Role};
use crate::step::ToolRequest;
use crate::timefmt::Zone;
use crate::{Seq, state};

/// The source of the steps of the fork that `started` began:
/// `compaction:<started>`.
#[must_use]
pub fn fork_source(started: Seq) -> Source {
    Source::new(format!("{FORK_SOURCE}{started}"))
}

/// The `compaction_started` seq of a fork step's source.
#[must_use]
pub fn fork_of(source: &Source) -> Option<Seq> {
    source.as_str().strip_prefix(FORK_SOURCE)?.parse::<u64>().ok().map(Seq)
}

/// The `tool_use` blocks of a response's content, in order.
#[must_use]
pub fn tool_uses(model_step: Seq, content: &Json) -> Vec<ToolRequest> {
    let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default();
    blocks
        .iter()
        .filter(|b| b["type"] == "tool_use")
        .map(|b| ToolRequest {
            name: b["name"].as_str().unwrap_or_default().to_owned(),
            input: b["input"].clone(),
            call: ToolCall {
                model_step,
                tool_use_id: b["id"].as_str().unwrap_or_default().to_owned(),
            },
        })
        .collect()
}

/// The text blocks of a response's content, joined.
fn text_of(content: &Json) -> String {
    let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default();
    let texts: Vec<&str> =
        blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
    texts.join("\n")
}

/// A compaction in progress.
#[derive(Debug, Clone, PartialEq)]
pub struct Open {
    pub started: Seq,
    pub event: CompactionStarted,
}

/// The kinds that start or end a compaction.
const ENDS: &str = "'compaction_started','compaction_completed','compaction_failed'";

/// The compaction in progress: a `compaction_started` with no
/// `compaction_completed` or `compaction_failed` (invariant 1: at most one).
///
/// # Errors
///
/// Log failures.
pub fn open(store: &Store) -> crate::log::Result<Option<Open>> {
    let last: Option<i64> = store.db().query_row(
        &format!("SELECT MAX(seq) FROM events WHERE kind IN ({ENDS})"),
        [],
        |r| r.get(0),
    )?;
    let Some(seq) = last.and_then(|n| u64::try_from(n).ok()).map(Seq) else { return Ok(None) };
    Ok(store.read(seq..=seq)?.pop().and_then(|e| match e.kind {
        EventKind::CompactionStarted(s) => Some(Open { started: e.seq, event: s }),
        _ => None,
    }))
}

/// `run(reason)` step 1: appends `compaction_started` with the head and the
/// model of its prefix (the fork's model, R4) and commits. Returns its seq.
///
/// # Errors
///
/// No prefix at the head; log failures.
pub fn start(store: &mut Store, reason: CompactionReason) -> Result<Seq, ContextError> {
    let old_head = store.head()?;
    let model = context::start_at(store, old_head)?.prefix().model;
    let started = CompactionStarted { reason, old_head, model };
    Ok(store.append(NewEvent::new(EventKind::CompactionStarted(started)))?)
}

/// The events of the fork that `started` began.
fn fork_events(store: &Store, started: Seq) -> crate::log::Result<Vec<Event>> {
    let source = fork_source(started);
    Ok(store.tail(started)?.into_iter().filter(|e| e.source == source).collect())
}

fn started_at(store: &Store, started: Seq) -> Result<CompactionStarted, ContextError> {
    match store.read(started..=started)?.pop().map(|e| e.kind) {
        Some(EventKind::CompactionStarted(s)) => Ok(s),
        _ => Err(ContextError::Log(LogError::Storage {
            detail: format!("event {started} is not a compaction_started"),
        })),
    }
}

/// The size of `state.md` at `at`.
fn state_size(store: &Store, at: Seq) -> crate::log::Result<u64> {
    Ok(state::size_at(store.db(), at)?.unwrap_or(0))
}

fn user(text: &str) -> Message {
    Message { role: Role::User, content: vec![json!({"type": "text", "text": text})] }
}

/// The fork's request: `context::build(old_head)` up to `compaction_started`
/// (the last request's bytes, so the fork reads them from cache), the fork
/// prompt as one user message, then the fork's own steps. After each final
/// message that failed `check_output`, its error is a user message. It runs
/// on the head's model, so it pins that model's upstream ([`old_upstream`]).
///
/// # Errors
///
/// As [`context::build`].
pub fn fork_request(
    store: &Store,
    started: Seq,
    def: &Definition,
    zone: &Zone,
) -> Result<Request, ContextError> {
    let old_head = started_at(store, started)?.old_head;
    let mut req = context::build_before(store, old_head, started, def.max_tokens)?;
    req.upstream = old_upstream(def, &context::start_at(store, old_head)?.prefix());
    req.messages.push(user(&prompt(def)));
    let events = fork_events(store, started)?;
    let mut from = 0;
    for (i, e) in events.iter().enumerate() {
        let Some(text) = final_text(e) else { continue };
        req.messages.extend(context::render_fork(store, &events[from..=i])?);
        from = i + 1;
        let size = state_size(store, e.seq)?;
        if let Err(r) = check_output(&text, size, &def.limits, zone) {
            req.messages.push(user(&r.error));
        }
    }
    req.messages.extend(context::render_fork(store, &events[from..])?);
    Ok(req)
}

/// The text of a final message: a model step that ended `Ok` with no tool
/// calls.
fn final_text(e: &Event) -> Option<String> {
    match &e.kind {
        EventKind::StepCompleted(c) if c.outcome == Outcome::Ok => match &c.output {
            StepOutput::Model(r) if tool_uses(Seq(0), &r.content).is_empty() => {
                Some(text_of(&r.content))
            }
            _ => None,
        },
        _ => None,
    }
}

/// A fork that passed `check_output` (or failed it twice on `state.md`
/// only).
#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    pub output: Output,
    /// `(bytes, limit)`: `state.md` is still over the cap; raise `state_over_cap`.
    pub state_over: Option<(u64, u64)>,
    pub fork_steps: u32,
}

/// What the fork does next.
#[derive(Debug, Clone)]
pub enum Plan {
    /// The open tool calls of the fork's last model step.
    Tools(Vec<ToolRequest>),
    /// A model step with this request; `steps` fork steps ran before it.
    Model { request: Request, steps: u32 },
    /// Run [`complete`].
    Complete(Completion),
    /// Run [`fail`] with this error.
    Fail(String),
}

/// What a fork's events say about its last model step.
#[derive(Default)]
struct Scan {
    steps: u32,
    finals: u32,
    /// The last model step: its id, and its content if it ended `Ok`.
    last_model: Option<(Seq, Option<Json>)>,
    answered: BTreeSet<String>,
}

fn scan(events: &[Event]) -> Scan {
    let mut s = Scan::default();
    for e in events {
        match &e.kind {
            EventKind::StepStarted(st) if e.step_id == Some(e.seq) => {
                s.steps += 1;
                match &st.kind {
                    StepKind::Model => {
                        s.last_model = Some((e.seq, None));
                        s.answered.clear();
                    }
                    StepKind::Tool { call, .. } => {
                        s.answered.insert(call.tool_use_id.clone());
                    }
                }
            }
            EventKind::StepCompleted(c) => {
                if let Some((id, content)) = s.last_model.as_mut()
                    && e.step_id == Some(*id)
                {
                    *content = match (&c.outcome, &c.output) {
                        (Outcome::Ok, StepOutput::Model(r)) => Some(r.content.clone()),
                        _ => None,
                    };
                }
                if final_text(e).is_some() {
                    s.finals += 1;
                }
            }
            _ => {}
        }
    }
    s
}

/// `run(reason)` steps 2 and 3, one step at a time: the next action of the
/// fork that `started` began, from the log alone (`resume`).
///
/// # Errors
///
/// As [`fork_request`].
pub fn plan(
    store: &Store,
    started: Seq,
    def: &Definition,
    zone: &Zone,
) -> Result<Plan, ContextError> {
    let s = scan(&fork_events(store, started)?);
    let max = def.compaction.max_steps;
    let over = |n: u32| {
        (s.steps.saturating_add(n) > max).then(|| {
            Plan::Fail(format!(
                "the fork reached compaction.max_steps ({max}) without a final message"
            ))
        })
    };
    let model = || -> Result<Plan, ContextError> {
        if let Some(p) = over(1) {
            return Ok(p);
        }
        Ok(Plan::Model { request: fork_request(store, started, def, zone)?, steps: s.steps })
    };
    let Some((id, Some(content))) = &s.last_model else { return model() };
    let calls = tool_uses(*id, content);
    if !calls.is_empty() {
        let open: Vec<ToolRequest> =
            calls.into_iter().filter(|c| !s.answered.contains(&c.call.tool_use_id)).collect();
        if open.is_empty() {
            return model();
        }
        let n = u32::try_from(open.len()).unwrap_or(u32::MAX);
        return Ok(over(n).unwrap_or(Plan::Tools(open)));
    }
    let size = state_size(store, Seq(u64::MAX))?;
    let completion =
        |output, state_over| Plan::Complete(Completion { output, state_over, fork_steps: s.steps });
    match check_output(&text_of(content), size, &def.limits, zone) {
        Ok(output) => Ok(completion(output, None)),
        Err(_) if s.finals < 2 => model(),
        Err(r) => Ok(match r.output {
            Some(output) => completion(output, r.state_over),
            None => Plan::Fail(r.error),
        }),
    }
}

/// How a compaction ended: the alerts to write to stderr after the commit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ended {
    /// The new head, if the head moved.
    pub head: Option<Seq>,
    pub alerts: Vec<AlertRaised>,
}

/// `run(reason)` steps 4 and 5: `choose_head`, the prefix of `prefix` (its
/// context function's blocks, rendered here), then in one transaction one
/// `archive_added` per `<archive>` block, `compaction_completed` with
/// that prefix and the handoff, `context_plugin_failed` if the function
/// failed, `state_over_cap` if `state.md` is still over
/// the cap, `compaction_ineffective` if the new context is not under
/// `compaction.compact_at` (invariant 5), and `gc_blobs(new_head)`; then a
/// WAL checkpoint.
///
/// The new head is `compaction_started` when the prefix changes model,
/// thinking or `cache_ttl` (R17: no thinking block reaches another model).
/// When the agent was mid-turn and the new tail keeps none of its steps,
/// a `system` item wakes it to go on from the handoff.
///
/// # Errors
///
/// No `state_changed` in the log, a bad tail, log failures.
pub fn complete(
    store: &mut Store,
    open: &Open,
    done: Completion,
    prefix: impl Into<Render>,
    def: &Definition,
) -> Result<Ended, ContextError> {
    let render = prefix.into();
    let (started, old_head) = (open.started, open.event.old_head);
    let at = context::start_at(store, old_head)?.prefix();
    let reason = open.event.reason;
    let new_head = if reason == CompactionReason::ModelSwitch || switched(&at, &render.prefix) {
        started
    } else {
        choose_head(store, old_head, started, def)?
    };
    let kept = super::head::has_steps(&store.read(new_head.next()..started)?);
    let wake = !kept && mid_turn(store, old_head, started)?;
    let state_version = state::last(store.db())?.ok_or_else(|| LogError::Storage {
        detail: "no state_changed in the log: state::init must run before a compaction".into(),
    })?;
    let (prefix, failed) =
        super::rendered(store, &render, reason, state_version, &done.output.handoff)?;
    let before = context::size(store, old_head, def)?;
    let mut completed = CompactionCompleted {
        started,
        new_head,
        prefix,
        state_version,
        handoff: done.output.handoff,
        fork_steps: done.fork_steps,
        tokens: None,
    };
    let mut alerts: Vec<AlertRaised> = failed.map(|f| f.alert(started)).into_iter().collect();
    alerts.extend(done.state_over.map(|(n, cap)| AlertRaised::state_over_cap(n, cap)));
    let after = after_completion(store, &completed, def)?;
    completed.tokens = Some(CompactionTokens { before, after });
    let limit = def.compaction.compact_at;
    if after >= limit {
        alerts.push(AlertRaised::compaction_ineffective(after, limit, rearm_at(after, def)));
    }
    let source = fork_source(started);
    store.transaction(|tx| {
        for item in done.output.archive {
            let added =
                ArchiveAdded { text: item.text, about: item.about, from_version: state_version };
            state::archive::add(tx, added, source.clone())?;
        }
        let seq = tx.append(NewEvent::new(EventKind::CompactionCompleted(completed)))?;
        for alert in &alerts {
            tx.raise(alert)?;
        }
        if wake {
            tx.receive_system(seq, crate::inbox::text::compacted_mid_turn(started))?;
        }
        tx.gc_blobs(new_head)
    })?;
    store.checkpoint()?;
    Ok(Ended { head: Some(new_head), alerts })
}

/// The `compaction_failed` events since the last `compaction_completed`.
fn failures_in_a_row(store: &Store) -> crate::log::Result<u32> {
    let mut stmt = store.db().prepare_cached(&format!(
        "SELECT kind FROM events WHERE kind IN ({ENDS}) AND kind <> 'compaction_started'
         ORDER BY seq DESC"
    ))?;
    let mut rows = stmt.query([])?;
    let mut n = 0;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(0)? != "compaction_failed" {
            break;
        }
        n += 1;
    }
    Ok(n)
}

/// A fork that failed: `compaction_failed`; the head does not move. At
/// `compaction.max_failures` failures in a row, also the `compaction_failed`
/// alert and a pause by `Agentd` with its `paused` alert. One transaction.
///
/// # Errors
///
/// Log failures.
pub fn fail(
    store: &mut Store,
    started: Seq,
    error: &str,
    def: &Definition,
) -> crate::log::Result<Ended> {
    let n = failures_in_a_row(store)? + 1;
    let pause = (n >= def.compaction.max_failures.max(1))
        .then(|| format!("{n} compactions failed in a row. Run 'daffy compact --emergency'"));
    let alerts: Vec<AlertRaised> = pause
        .iter()
        .flat_map(|reason| [AlertRaised::compaction_failed(n, error), AlertRaised::paused(reason)])
        .collect();
    store.transaction(|tx| {
        let failed = CompactionFailed { started, error: error.to_owned() };
        tx.append(NewEvent::new(EventKind::CompactionFailed(failed)))?;
        if let Some(reason) = pause {
            tx.raise(&alerts[0])?;
            let paused = AgentPaused { by: PauseBy::Agentd, reason };
            tx.append(NewEvent::new(EventKind::AgentPaused(paused)))?;
            tx.raise(&alerts[1])?;
        }
        Ok(())
    })?;
    Ok(Ended { head: None, alerts })
}
