//! `next()` (`agentd/loop.md`): the next action, a pure function of the
//! log, the clock and the definition. The loop keeps no state that a
//! restart would lose.

use daffy_core::context::ContextError;
use daffy_core::definition::Definition;
use daffy_core::log::Store;
use daffy_core::log::payloads::{CompactionReason, Outcome, Prefix};
use daffy_core::step::ToolRequest;
use daffy_core::{Timestamp, compaction, context, control, inbox};

use super::facts::Facts;

/// What the loop does at a step boundary.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// 1. A newer valid definition is in the file.
    LoadDefinition,
    /// 2. Paused: sleep like idle; items and timers still arrive.
    Sleep,
    /// 3. A compaction has no end: its fork's next step, as
    ///    `core/compaction.md` `resume` gives it.
    ContinueFork,
    /// 4. The open tool calls of the last model step, in response order.
    RunTools(Vec<ToolRequest>),
    /// 5. `compaction::should_compact()` gave a reason: start a compaction.
    Compact(CompactionReason),
    /// 6 and 7. A model step; `turn_steps` counts it.
    CallModel { turn_steps: u32 },
    /// `limits.turn_steps` would pass: pause by `Agentd` and raise `paused`.
    PauseTurn { steps: u32, limit: u32 },
    /// The context is at `compaction.max_tokens` before a compaction or a
    /// model step. Pause by `Agentd`. A durable agent raises `paused`
    /// (`core/compaction.md`, "Failure behavior"); a procedure call
    /// fails (`core/harness.md`, "Profiles").
    PauseFull { size: u64, max: u64 },
    /// 8. Nothing to do.
    GoIdle,
}

impl Action {
    /// The action's name, for stderr and tests.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::LoadDefinition => "load_definition",
            Self::Sleep => "sleep",
            Self::ContinueFork => "continue_fork",
            Self::RunTools(_) => "run_tools",
            Self::Compact(_) => "compact",
            Self::CallModel { .. } => "call_model",
            Self::PauseTurn { .. } => "pause_turn",
            Self::PauseFull { .. } => "pause_full",
            Self::GoIdle => "go_idle",
        }
    }
}

/// What `next()` reads besides the log: the definition in effect.
pub struct Now<'a> {
    pub def: &'a Definition,
    /// Its version.
    pub loaded: &'a str,
    /// The version of the definition file when it is valid.
    pub file: Option<&'a str>,
    /// The prefix of `def` and this binary, for the `ModelSwitch` check.
    pub prefix: &'a Prefix,
    /// A `daffy compact` waits.
    pub operator: bool,
    /// The clock's time, for the ambient wake.
    pub at: Timestamp,
    /// The procedure profile (`core/harness.md`, "Profiles"): it compacts
    /// on `Threshold` only, and fails at `compaction.max_tokens`.
    pub procedure: bool,
}

/// `next()`.
///
/// # Errors
///
/// Log failures; a context whose size cannot be read.
pub fn next(store: &Store, now: &Now<'_>) -> Result<Action, ContextError> {
    let (def, loaded, file) = (now.def, now.loaded, now.file);
    if file.is_some_and(|v| v != loaded) {
        return Ok(Action::LoadDefinition);
    }
    if control::paused(store)?.is_some() {
        return Ok(Action::Sleep);
    }
    let facts = Facts::of(store)?;
    if facts.compaction_open {
        return Ok(Action::ContinueFork);
    }
    let action = if !facts.open_calls.is_empty() {
        Action::RunTools(facts.open_calls.clone())
    } else if let Some(reason) = compaction::should_compact(store, def, now.prefix, now.operator)?
        .filter(|r| !now.procedure || *r == CompactionReason::Threshold)
    {
        Action::Compact(reason)
    } else if mid_turn(&facts) || inbox::should_wake(store, def.channels.ambient_wake, now.at)? {
        Action::CallModel { turn_steps: facts.next_turn_steps(true) }
    } else {
        Action::GoIdle
    };
    Ok(limit(full(store, def, action)?, &facts, def.limits.turn_steps))
}

/// The ceiling: a compaction or a model step on a context at
/// `compaction.max_tokens` does not start. The fork of a compaction would
/// have no room. A durable agent waits for the operator's emergency
/// compaction; in a procedure call nothing makes room.
fn full(store: &Store, def: &Definition, action: Action) -> Result<Action, ContextError> {
    if !matches!(action, Action::Compact(_) | Action::CallModel { .. }) {
        return Ok(action);
    }
    Ok(at_max(store, def)?.map_or(action, |(size, max)| Action::PauseFull { size, max }))
}

/// `context::size()` and `compaction.max_tokens` when the size is at
/// the ceiling.
///
/// # Errors
///
/// As [`context::size`].
pub(super) fn at_max(store: &Store, def: &Definition) -> Result<Option<(u64, u64)>, ContextError> {
    let max = def.compaction.max_tokens;
    let size = context::size(store, store.head()?, def)?;
    Ok((size >= max).then_some((size, max)))
}

/// Check 6: the last non-fork step is a tool step, so the model has not
/// seen its result. Also a model step that did not end `Ok`: after the
/// resume, the loop calls the model again (`core/step.md`, `run`).
fn mid_turn(f: &Facts) -> bool {
    f.last_step.as_ref().is_some_and(|l| l.tool || l.outcome != Some(Outcome::Ok))
}

/// Invariant 9: a step that would pass `limits.turn_steps` does not start.
fn limit(action: Action, f: &Facts, limit: Option<u32>) -> Action {
    let Some(limit) = limit else { return action };
    let done = if f.turn_ended { 0 } else { f.limited_steps };
    let adds = match &action {
        Action::RunTools(calls) => u32::try_from(calls.len()).unwrap_or(u32::MAX),
        Action::CallModel { .. } => 1,
        _ => return action,
    };
    if done.saturating_add(adds) > limit {
        Action::PauseTurn { steps: done, limit }
    } else {
        action
    }
}
