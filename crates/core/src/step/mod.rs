//! Steps (`spec/core/step.md`): one model call or one tool call, the unit of
//! durability. A step is a set of events in the log: `step_started` commits
//! before the effect, then `pre_step` hooks, permit and validate, the
//! effect, `post_step` hooks, `files::observe`, and `step_completed` with
//! the events it agrees with, in one transaction.
//!
//! The loop builds a [`Runner`] at each step boundary, from the definition
//! loaded there, and calls [`Runner::run_parallel`] for the tool calls of a
//! model response or [`Runner::run_model`] for a model call. A model step
//! that ends other than `Ok` also pauses the agent (`agent_paused`) in its
//! `step_completed` transaction.
//!
//! Failed model calls fall into the five classes of "Calls to fleetd"
//! ([`ErrorClass`](crate::provider::ErrorClass)). Waits between retries go
//! through a [`Sleep`], so tests use [`FakeSleep`] and a `FakeClock`. A wait
//! also ends on the loop's pause and kill signals ([`Sleep::interrupted`]):
//! the step then stays in flight, and its next run reruns it with the same
//! `step_id` and attempt.
//!
//! [`Runner::recover`] runs once at startup: it reads the `steps` projection
//! ([`StepsTable`], [`in_flight`]) and completes each in-flight step by its
//! stored policy, with the same `step_id` for a rerun.

mod backoff;
mod key;
mod model;
mod recover;
mod table;
pub mod text;
mod tool;

use std::sync::Mutex;

use serde_json::Value;

use crate::children::Kind;
use crate::definition::Definition;
use crate::hooks::{Gate, HookPoint, Hooks, StepInfo, Subject, Verdict, logged};
use crate::log::payloads::{StepCompleted, ToolCall};
use crate::log::{EventKind, LogError, NewEvent, Outputs, Result, Source, StepLink, Store};
use crate::provider::{Provider, Request};
use crate::timefmt::Zone;
use crate::tools::{Enabled, Files, Registry};
use crate::{Clock, Seq, Timestamp};

pub use backoff::{CEILING, FIRST, FakeSleep, Sleep, SleepFuture, TokioSleep};
pub use key::IdemKey;
pub use recover::{RecoverError, Recovered, Remodel};
pub use table::{InFlight, StepsTable, TABLE, in_flight};

/// Everything a step needs, for one step boundary. The loop builds it from
/// the definition loaded at the boundary (`core/hooks.md`, invariant 7).
pub struct Runner<'a> {
    /// The agent's writer: the one write connection of the log, shared
    /// with the inbox, the channels, the timer tools and the control socket
    /// (`agentd/loop.md`, "Writer"). The runner locks it only for one read
    /// or one transaction at a time, never across an effect, a hook or a
    /// model call, so receives and control writes go on while a step runs.
    pub store: &'a Mutex<Store>,
    /// The definition loaded at this step boundary: limits, `tools.workdir`.
    pub def: &'a Definition,
    /// The tools of this binary.
    pub registry: &'a Registry,
    /// `tools.enabled` with the time each tool was disabled (permit).
    pub enabled: &'a Enabled,
    /// The hooks of `def`.
    pub hooks: &'a Hooks,
    /// View, guard and observe (`agentd/files.md`).
    pub files: &'a dyn Files,
    /// `<data>/outputs/`: full text of a capped tool result.
    pub outputs: &'a Outputs,
    pub clock: &'a dyn Clock,
    /// `def.timezone`, for every time the model sees.
    pub zone: &'a Zone,
    /// The model provider (`core/provider.md`).
    pub provider: &'a dyn Provider,
    /// Waits between retries of a failed model call, and the loop's pause
    /// and stop that end one ([`Sleep::interrupted`]).
    pub sleep: &'a dyn Sleep,
    /// The source of the step's events: `agentd`, or `compaction:<seq>` for
    /// a fork step (whose tools are limited to `tools::FORK_TOOLS`).
    pub source: Source,
    /// One line on agentd's stderr per alert, written after its commit.
    pub stderr: &'a (dyn Fn(&str) + Sync),
}

/// One tool call from a model response.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolRequest {
    /// The tool's name, as the model gave it.
    pub name: String,
    /// The tool input, as the model gave it.
    pub input: Value,
    /// The `tool_use` block it answers.
    pub call: ToolCall,
}

/// One model call.
#[derive(Debug)]
pub struct ModelRequest<'r> {
    /// The request `context::build` made.
    pub request: &'r Request,
    /// `context::size()`, for the `pre_step` hook input.
    pub tokens: u64,
    /// `turn_steps` (glossary), for the `pre_step` hook input.
    pub turn_steps: u32,
    /// Events that commit with `step_started`, before it: the
    /// `inbox_delivered` of a delivery (`core/log.md`, "Transactions").
    pub with: Vec<NewEvent>,
}

/// A completed step.
#[derive(Debug, Clone, PartialEq)]
pub struct Ran {
    pub step_id: Seq,
    /// The step's `step_completed` payload.
    pub completed: StepCompleted,
}

impl Runner<'_> {
    /// Runs `f` on the writer, holding its lock only for `f`.
    ///
    /// # Errors
    ///
    /// The error of `f`; [`LogError::Storage`] when a writer panicked
    /// while it held the lock.
    fn write<T>(&self, f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
        let mut store = self
            .store
            .lock()
            .map_err(|_| LogError::Storage { detail: "the store lock is poisoned".into() })?;
        f(&mut store)
    }

    /// Whether this step runs in a compaction fork.
    fn fork(&self) -> bool {
        self.source.family() == "compaction"
    }

    /// What this log is (`core/children.md`): a child's definition `name`
    /// is its path.
    fn kind(&self) -> Kind {
        Kind::of(&self.def.name)
    }

    /// `kind` as an event of this runner's source, linked by `step`.
    fn event(&self, kind: EventKind, step: StepLink) -> NewEvent {
        NewEvent::new(kind).source(self.source.clone()).step(step)
    }

    /// `gate`'s `hook_verdict` events, as events of `step_id`.
    fn verdicts(&self, gate: &Gate, step_id: Seq) -> Vec<NewEvent> {
        gate.events(StepLink::Of(step_id))
            .into_iter()
            .map(|e| e.source(self.source.clone()))
            .collect()
    }

    /// Milliseconds since `start`.
    fn since(&self, start: Timestamp) -> u64 {
        u64::try_from(self.clock.now().saturating_since(start).as_millis()).unwrap_or(u64::MAX)
    }

    /// Step 2: the `pre_step` gate. A rerun uses the verdicts already logged
    /// for the step and calls no hook (invariant 9). `Some`: the step is
    /// blocked; its verdicts commit with `step_completed{Blocked}`. `None`:
    /// the verdicts are committed and the step goes on.
    ///
    /// # Errors
    ///
    /// Log failures.
    fn pre_step(&mut self, step_id: Seq, attempt: u32, step: StepInfo) -> Result<Option<Gate>> {
        let logged = self.write(|s| logged(s, step_id, attempt, HookPoint::PreStep))?;
        let gate = match logged {
            Some(verdicts) => Gate::from_logged(&verdicts),
            None => self.hooks.run_gate(
                HookPoint::PreStep,
                &Subject::Step { step_id, attempt, step, output: None },
            ),
        };
        if gate.verdict == Verdict::Block {
            return Ok(Some(gate));
        }
        let events = self.verdicts(&gate, step_id);
        if !events.is_empty() {
            self.write(|s| s.append_all(events))?;
        }
        Ok(None)
    }

    /// Step 5: the `post_step` gate on `output`. Its verdicts commit with
    /// `step_completed`.
    fn post_step(&self, step_id: Seq, attempt: u32, step: StepInfo, output: String) -> Gate {
        self.hooks.run_gate(
            HookPoint::PostStep,
            &Subject::Step { step_id, attempt, step, output: Some(output) },
        )
    }
}

#[cfg(test)]
mod tests;
