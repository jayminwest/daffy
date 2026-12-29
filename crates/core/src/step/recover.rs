//! `recover()` (`core/step.md`): at startup, before the loop runs, every
//! in-flight step completes by the policy its `step_started` stored, not the
//! policy of this binary. A step whose attempts all crashed agentd
//! `limits.poison` times is poisoned instead (R6), unless it is a `Verify`
//! step whose check says it happened: it completes `Ok`. A rerun uses the
//! `pre_step` verdicts already in the log (R13, through `Runner::pre_step`).

use std::time::Duration;

use super::{InFlight, Runner, ToolRequest, in_flight, text};
use crate::codemode::Journal;
use crate::context::ContextError;
use crate::log::payloads::{
    AgentPaused, AlertRaised, EffectPolicy, Outcome, PauseBy, StepCompleted, StepKind, StepOutput,
    StepPoisoned, StepStarted, ToolOutput,
};
use crate::log::{EventKind, LogError, NewEvent, Source, StepLink, Store};
use crate::provider::Request;
use crate::tools::VerifyResult;
use crate::{Seq, Timestamp};

/// What a rerun of an in-flight model step calls the model with. The loop
/// builds it from the step's source: `context::build` over the head and the
/// turn's `turn_steps` (the `inbox_delivered` of the first attempt is
/// already in the log), or `compaction::fork_request` for a fork step.
#[derive(Debug, Clone)]
pub struct Remodel {
    pub request: Request,
    /// `context::size()`, for the `pre_step` hook input.
    pub tokens: u64,
    /// `turn_steps` (glossary), for the `pre_step` hook input.
    pub turn_steps: u32,
}

/// What `recover()` did, for `agentd_started`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Recovered {
    /// Steps that were in flight; each one is now complete.
    pub in_flight: u32,
    /// Of those, the steps that were poisoned.
    pub poisoned: u32,
}

/// A failure of `recover()`. The steps it did not complete stay in flight;
/// the next start recovers them again.
#[derive(Debug, thiserror::Error)]
pub enum RecoverError {
    #[error(transparent)]
    Log(#[from] LogError),
    /// The request of a model step to rerun cannot be built.
    #[error(transparent)]
    Context(#[from] ContextError),
}

/// An in-flight step as its last `step_started` logged it.
struct Pending {
    step: InFlight,
    started: StepStarted,
    source: Source,
    /// When the first attempt started: the time the model sees.
    first: Timestamp,
}

impl Runner<'_> {
    /// `recover()`: completes every in-flight step, in `seq` order
    /// (`core/step.md`). Runs once at startup with the last logged
    /// definition (`agentd/startup.md`, step 9); `down` is how long agentd
    /// was down, for the `Interrupted` text. `remodel` gives the request of
    /// a model step to rerun, from the store and the step's source. When it returns, no step is in flight
    /// (invariant 6).
    ///
    /// # Errors
    ///
    /// Log failures, and a model request that cannot be built.
    pub async fn recover(
        &mut self,
        down: Duration,
        remodel: &dyn Fn(&Store, &Source) -> Result<Remodel, ContextError>,
    ) -> Result<Recovered, RecoverError> {
        let steps = self.write(|s| in_flight(s))?;
        let mut done = Recovered::default();
        for step in steps {
            let s = self.write(|store| started(store, step))?;
            let own = std::mem::replace(&mut self.source, s.source.clone());
            let poisoned = self.recover_one(&s, down, remodel).await;
            self.source = own;
            done.poisoned += u32::from(poisoned?);
            done.in_flight += 1;
        }
        Ok(done)
    }

    /// Steps 1-4 of `recover()` for one step. `true`: it was poisoned.
    async fn recover_one(
        &mut self,
        s: &Pending,
        down: Duration,
        remodel: &dyn Fn(&Store, &Source) -> Result<Remodel, ContextError>,
    ) -> Result<bool, RecoverError> {
        let (id, attempt) = (s.step.step_id, s.step.attempt);
        let tool = match &s.started.kind {
            StepKind::Tool { name, call } => Some(ToolRequest {
                name: name.clone(),
                input: s.started.input.clone(),
                call: call.clone(),
            }),
            StepKind::Model => None,
        };
        if attempt >= self.def.limits.poison {
            // A `Verify` step whose last attempt had its effect needs no run:
            // it completes `Ok`, so the log agrees with the world.
            if let Some(call) = tool.as_ref().filter(|_| s.step.policy == EffectPolicy::Verify)
                && let VerifyResult::Happened(output) = self.verify_tool(id, attempt, call)
            {
                self.complete_verified(id, attempt, call, output)?;
                return Ok(false);
            }
            self.end(s, Outcome::Poisoned, text::poisoned(attempt))?;
            return Ok(true);
        }
        let surface = |r: &Self| text::interrupted(s.first, down, r.zone);
        let Some(call) = tool else {
            if s.step.policy == EffectPolicy::Rerun {
                let again = self.write(|store| Ok(remodel(store, &s.source)))??;
                // Recovery's sleeper has no loop signals, so its rerun cannot
                // be cut short; were it ever, the step still completes here
                // (invariant 6, `core/step.md`).
                if self.rerun_model(id, attempt + 1, &again, Vec::new()).await?.is_none() {
                    self.end(s, Outcome::Interrupted, surface(self))?;
                }
            } else {
                self.end(s, Outcome::Interrupted, surface(self))?;
            }
            return Ok(false);
        };
        match s.step.policy {
            EffectPolicy::Rerun => {
                self.rerun_tool(id, attempt + 1, &call)?;
            }
            EffectPolicy::Verify => match self.verify_tool(id, attempt, &call) {
                VerifyResult::Happened(output) => {
                    self.complete_verified(id, attempt, &call, output)?;
                }
                VerifyResult::NotHappened => {
                    self.rerun_tool(id, attempt + 1, &call)?;
                }
                VerifyResult::CannotTell => self.end(s, Outcome::Interrupted, surface(self))?,
            },
            EffectPolicy::Surface => self.end(s, Outcome::Interrupted, surface(self))?,
        }
        Ok(false)
    }

    /// Completes `s` with no effect: `Interrupted`, or `Poisoned` with
    /// `step_poisoned` and the `poisoned` alert. A model step also pauses
    /// the agent by `Agentd`, with the `paused` alert. A `codemode` step's
    /// open gateway calls close first, `unknown` (codemode invariant 5).
    /// One transaction; the alert lines go to stderr after it commits.
    fn end(&self, s: &Pending, outcome: Outcome, text: String) -> Result<(), LogError> {
        let id = s.step.step_id;
        let poisoned = outcome == Outcome::Poisoned;
        let mut alerts = Vec::new();
        if poisoned {
            let what = s.step.tool.as_deref().unwrap_or("model");
            alerts.push(AlertRaised::poisoned(id, what, s.step.attempt));
        }
        let pause = s.step.tool.is_none().then(|| format!("model step {id}: {text}"));
        if let Some(reason) = &pause {
            alerts.push(AlertRaised::paused(reason));
        }
        let threshold = self.def.limits.blob_threshold;
        let duration_ms = self.since(s.first);
        self.write(|store| {
            store.transaction(|tx| {
                for call in Journal::read(tx.db(), id)?.close() {
                    let kind = EventKind::GatewayCallCompleted(call);
                    tx.append(self.event(kind, StepLink::Of(id)))?;
                }
                if poisoned {
                    let p = StepPoisoned { attempts: s.step.attempt, last_error: None };
                    tx.append(self.event(EventKind::StepPoisoned(p), StepLink::Of(id)))?;
                }
                let output = match s.step.tool {
                    Some(_) => StepOutput::Tool(ToolOutput {
                        body: tx.output_body(text, threshold)?,
                        is_error: true,
                        view: None,
                        blocked_by: None,
                    }),
                    None => StepOutput::Failed { error: text },
                };
                let done = StepCompleted { outcome, output, duration_ms, verified: false };
                tx.append(self.event(EventKind::StepCompleted(done), StepLink::Of(id)))?;
                if let Some(reason) = pause {
                    let paused = AgentPaused { by: PauseBy::Agentd, reason };
                    tx.append(NewEvent::new(EventKind::AgentPaused(paused)))?;
                }
                for alert in &alerts {
                    tx.raise(alert)?;
                }
                Ok(())
            })
        })?;
        for alert in alerts {
            (self.stderr)(&alert.line());
        }
        Ok(())
    }
}

/// `step`'s last `step_started`, its source and the time of its first.
fn started(store: &mut Store, step: InFlight) -> Result<Pending, LogError> {
    let missing = |seq: Seq| LogError::Storage {
        detail: format!("in-flight step {} has no step_started at {seq}", step.step_id),
    };
    let last = store.read(step.started_seq..=step.started_seq)?.pop();
    let Some(last) = last else { return Err(missing(step.started_seq)) };
    let EventKind::StepStarted(started) = last.kind else { return Err(missing(step.started_seq)) };
    let first = match store.read(step.step_id..=step.step_id)?.pop() {
        Some(e) => e.ts,
        None => last.ts,
    };
    Ok(Pending { step, started, source: last.source, first })
}
