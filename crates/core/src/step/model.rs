//! Model steps: the call, the five classes of a failed call ("Calls to
//! fleetd"), and the pause of a model step that does not end `Ok`.

use std::time::Duration;

use super::backoff::{Backoff, signalled};
use super::{ModelRequest, Ran, Remodel, Runner, in_flight, text};
use crate::hooks::StepInfo;
use crate::log::payloads::{
    AgentPaused, AlertRaised, EffectPolicy, ModelId, ModelInput, Outcome, PauseBy, Response,
    StepCompleted, StepKind, StepOutput, StepStarted,
};
use crate::log::{EventKind, NewEvent, Result, StepLink};
use crate::provider::{ErrorClass, ProviderError, StopReason, serialize};
use crate::{Hash, Seq, Timestamp, failpoint};

/// How the call of a model step ended, after every retry.
enum Called {
    Ok(Response),
    /// fleetd refused it: the effect did not run.
    Refused(String),
    /// Rejected, or upstream failures past `limits.model_retries`. The hint,
    /// when there is one, is for the pause: the definition field that the
    /// provider's refusal names.
    Failed(String, Option<&'static str>),
    /// The loop was paused or stopped during a wait: no try started after
    /// it, and the step stays in flight (`core/step.md`, "Calls to fleetd").
    Interrupted,
}

/// What a failed call of its class does (`core/step.md`, "Calls to fleetd").
enum After {
    /// Wait this long, then call again.
    Wait(Duration),
    /// The step ends this way.
    End(Called),
}

/// The `retry-after` of a failed call, when it carried one.
fn retry_after_of(err: &ProviderError) -> Option<Duration> {
    match err {
        ProviderError::UpstreamDown { retry_after, .. }
        | ProviderError::Upstream { retry_after, .. } => *retry_after,
        _ => None,
    }
}

/// The reason of a refusal, or the error's own words.
fn reason_of(err: &ProviderError) -> String {
    match err {
        ProviderError::Refused { reason } => reason.clone(),
        other => other.to_string(),
    }
}

impl Runner<'_> {
    /// Runs one model step (`core/step.md`, `run`). `step_started` commits
    /// with `call.with`, before the call. A failed call is retried by its
    /// class; a retry is not a new attempt. A step that does not end `Ok`
    /// pauses the agent in its `step_completed` transaction: by `Fleetd`
    /// for a refusal, else by `Agentd` with the `paused` alert.
    ///
    /// A model step of this source that is in flight reruns here instead,
    /// with its own `step_id` and attempt: a pause or a stop ended its retry
    /// wait, and the resume reruns it (`core/step.md`, "Calls to fleetd").
    ///
    /// # Errors
    ///
    /// Log failures. The step then stays in flight; recovery reruns it.
    ///
    /// `None`: a pause or a stop ended a retry wait. No `step_completed` is
    /// written, the step stays in flight, and the loop sees the signal at
    /// its next boundary.
    pub async fn run_model(&mut self, call: ModelRequest<'_>) -> Result<Option<Ran>> {
        if let Some((step_id, attempt)) = self.in_flight_model()? {
            let again = Remodel {
                request: call.request.clone(),
                tokens: call.tokens,
                turn_steps: call.turn_steps,
            };
            return self.rerun_model(step_id, attempt, &again, call.with).await;
        }
        let start = self.clock.now();
        let mut events = call.with;
        events.push(
            self.event(
                EventKind::StepStarted(self.model_started(call.request, 1)?),
                StepLink::This,
            ),
        );
        let step_id = *self.write(|s| s.append_all(events))?.last().unwrap_or(&Seq(0));
        let info = StepInfo::Model {
            model: call.request.model.clone(),
            tokens: call.tokens,
            turn_steps: call.turn_steps,
        };
        self.model_attempt(step_id, 1, start, call.request, info).await
    }

    /// The in-flight model step of this runner's source: its `step_id` and
    /// attempt. A pause or a stop ended its retry wait, so it has no
    /// `step_completed` and the resume reruns it, with the same `step_id` and
    /// attempt (`core/step.md`, "Calls to fleetd").
    ///
    /// # Errors
    ///
    /// Log failures.
    fn in_flight_model(&self) -> Result<Option<(Seq, u32)>> {
        let open = self.write(|s| {
            s.open_projections()?;
            in_flight(s)
        })?;
        for step in open {
            if step.tool.is_some() {
                continue;
            }
            let started = self.write(|s| s.read(step.started_seq..=step.started_seq))?;
            if started.first().is_some_and(|e| e.source == self.source) {
                return Ok(Some((step.step_id, step.attempt)));
            }
        }
        Ok(None)
    }

    /// Reruns the in-flight model step `step_id` as `attempt` with the
    /// request `again` gives: a new `step_started` with the same `step_id`,
    /// then steps 2-7. `with` commits before it, as in [`Runner::run_model`].
    /// For `recover()`, and for the step whose retry wait a pause or a stop
    /// ended.
    ///
    /// # Errors
    ///
    /// As [`Runner::run_model`].
    pub(super) async fn rerun_model(
        &mut self,
        step_id: Seq,
        attempt: u32,
        again: &Remodel,
        with: Vec<NewEvent>,
    ) -> Result<Option<Ran>> {
        let start = self.clock.now();
        let mut events = with;
        let started = EventKind::StepStarted(self.model_started(&again.request, attempt)?);
        events.push(self.event(started, StepLink::Of(step_id)));
        self.write(|s| s.append_all(events))?;
        let info = StepInfo::Model {
            model: again.request.model.clone(),
            tokens: again.tokens,
            turn_steps: again.turn_steps,
        };
        self.model_attempt(step_id, attempt, start, &again.request, info).await
    }

    /// A model step's `step_started` for `attempt`: model calls are always
    /// `Rerun`.
    fn model_started(&self, req: &crate::provider::Request, attempt: u32) -> Result<StepStarted> {
        let bytes = serialize(req, &self.def.provider);
        let input = ModelInput {
            model: ModelId(req.model.clone()),
            reasoning: req.reasoning,
            request_hash: Hash::of(&bytes),
            bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        };
        Ok(StepStarted {
            kind: StepKind::Model,
            input: serde_json::to_value(input)?,
            policy: EffectPolicy::Rerun,
            attempt,
        })
    }

    /// Steps 2-7 of a model step whose `step_started` is committed. `None`: a
    /// pause or a stop ended a retry wait, so the step stays in flight
    /// (`core/step.md`, "Calls to fleetd").
    async fn model_attempt(
        &mut self,
        step_id: Seq,
        attempt: u32,
        start: Timestamp,
        req: &crate::provider::Request,
        info: StepInfo,
    ) -> Result<Option<Ran>> {
        if let Some(gate) = self.pre_step(step_id, attempt, info.clone())? {
            let hook = gate.hook.clone().unwrap_or_default();
            let error = text::blocked_by_hook(&hook, &gate.reason);
            let events = self.verdicts(&gate, step_id);
            let pause = (PauseBy::Agentd, format!("model step {step_id} was {error}"));
            let done = self.finish(
                step_id,
                start,
                Outcome::Blocked,
                StepOutput::Failed { error },
                events,
                Some(pause),
            );
            return done.map(Some);
        }
        let ran = match self.call(step_id, attempt, req).await? {
            Called::Ok(response) => {
                let content = response.content.to_string();
                let gate = self.post_step(step_id, attempt, info, content);
                let events = self.verdicts(&gate, step_id);
                self.finish(step_id, start, Outcome::Ok, StepOutput::Model(response), events, None)
            }
            Called::Refused(reason) => {
                let error = text::blocked_by_fleetd(&reason);
                let output = StepOutput::Failed { error };
                self.finish(
                    step_id,
                    start,
                    Outcome::Blocked,
                    output,
                    Vec::new(),
                    Some((PauseBy::Fleetd, reason)),
                )
            }
            Called::Failed(error, hint) => {
                let gate = self.post_step(step_id, attempt, info, error.clone());
                let events = self.verdicts(&gate, step_id);
                let mut reason = format!("model step {step_id} failed: {error}");
                if let Some(hint) = hint {
                    reason.push_str(". ");
                    reason.push_str(hint);
                }
                self.finish(
                    step_id,
                    start,
                    Outcome::Error,
                    StepOutput::Failed { error },
                    events,
                    Some((PauseBy::Agentd, reason)),
                )
            }
            // No `step_completed`: the step stays in flight, and its next run
            // reruns it (`core/step.md`, "Calls to fleetd").
            Called::Interrupted => return Ok(None),
        }?;
        Ok(Some(ran))
    }

    /// Step 4: the call, with retries by class (`core/step.md`, "Calls to
    /// fleetd"). A failed call is retried by its class or ends the step, as
    /// [`Runner::after_failure`] says.
    async fn call(
        &mut self,
        step_id: Seq,
        attempt: u32,
        req: &crate::provider::Request,
    ) -> Result<Called> {
        // The jitter of each wait: the agents of a fleet retry out of step.
        let seed = u64::try_from(self.clock.now().as_millis()).unwrap_or(0) ^ step_id.0;
        let mut backoff = Backoff::new(seed);
        let mut retries = 0;
        // The class of the current outage, its start, and whether it was alerted.
        let mut outage: Option<(ErrorClass, Timestamp, bool)> = None;
        loop {
            failpoint::effect_starts(step_id, EffectPolicy::Rerun);
            let result = self.provider.call(req, step_id, attempt).await;
            failpoint::effect_ends(step_id, EffectPolicy::Rerun, result.is_ok());
            let err = match result {
                Ok(response) => return Ok(Called::Ok(response)),
                Err(e) => e,
            };
            match self.after_failure(&err, &mut outage, &mut retries, &mut backoff)? {
                After::Wait(wait) => {
                    // A wait ends early on the loop's pause and kill signals,
                    // and no try starts after one (`core/step.md`, "Calls to
                    // fleetd").
                    if signalled(self.sleep.sleep(wait), self.sleep.interrupted()).await {
                        return Ok(Called::Interrupted);
                    }
                }
                After::End(called) => return Ok(called),
            }
        }
    }

    /// What a failed call of its class does (`core/step.md`, "Calls to
    /// fleetd"). An outage of a class runs from its first failed call to the
    /// next call that ends another way: past `limits.fleetd_wait` it raises
    /// `fleetd_unreachable` once, and past `limits.upstream_wait`
    /// `upstream_down` once. Upstream down retries with no limit and never
    /// pauses; upstream fails retries at most `limits.model_retries` times
    /// (O26).
    fn after_failure(
        &mut self,
        err: &ProviderError,
        outage: &mut Option<(ErrorClass, Timestamp, bool)>,
        retries: &mut u32,
        backoff: &mut Backoff,
    ) -> Result<After> {
        let class = err.class();
        let now = self.clock.now();
        let (fleetd_wait, upstream_wait) =
            (self.def.limits.fleetd_wait, self.def.limits.upstream_wait);
        // A call of another class ends the outage of the one before it.
        let (since, alerted) = match *outage {
            Some((c, since, alerted)) if c == class => (since, alerted),
            _ => (now, false),
        };
        let alerted = match class {
            ErrorClass::Unreachable => {
                self.outage_alert(class, since, now, alerted, fleetd_wait, err)?
            }
            ErrorClass::UpstreamDown => {
                self.outage_alert(class, since, now, alerted, upstream_wait, err)?
            }
            _ => alerted,
        };
        *outage = Some((class, since, alerted));
        Ok(match class {
            ErrorClass::Unreachable | ErrorClass::UpstreamDown => {
                After::Wait(backoff.next(retry_after_of(err)))
            }
            ErrorClass::UpstreamFails if *retries < self.def.limits.model_retries => {
                *retries += 1;
                After::Wait(backoff.next(retry_after_of(err)))
            }
            ErrorClass::UpstreamFails => {
                let error = format!("{err} (gave up after {} retries)", *retries);
                After::End(Called::Failed(error, None))
            }
            ErrorClass::Rejected => After::End(Called::Failed(err.to_string(), err.pause_hint())),
            ErrorClass::Refused => After::End(Called::Refused(reason_of(err))),
        })
    }

    /// Raises the alert of the outage `class` that started at `since`, when
    /// it is `limit` old and `alerted` is false, and says whether it is now
    /// alerted (`core/log.md`, "Alerts"): `fleetd_unreachable` or, with the
    /// upstream and the last error, `upstream_down`.
    fn outage_alert(
        &mut self,
        class: ErrorClass,
        since: Timestamp,
        now: Timestamp,
        alerted: bool,
        limit: Duration,
        err: &ProviderError,
    ) -> Result<bool> {
        if alerted || now.saturating_since(since) < limit {
            return Ok(alerted);
        }
        let alert = match class {
            ErrorClass::Unreachable => AlertRaised::fleetd_unreachable(since),
            _ => AlertRaised::upstream_down(&self.def.provider.upstream, since, &err.brief()),
        };
        self.alert(&alert)?;
        Ok(true)
    }

    /// Raises `alert` in a transaction of its own, then writes its line.
    fn alert(&mut self, alert: &AlertRaised) -> Result<()> {
        self.write(|s| s.transaction(|tx| tx.raise(alert)))?;
        (self.stderr)(&alert.line());
        Ok(())
    }

    /// Step 7 of a model step: hook verdicts, `step_completed`, and the
    /// pause of a step that did not end `Ok`, in one transaction. A pause
    /// by `Agentd` raises `paused` (`agentd/loop.md`, "Pause"). A step that
    /// stopped at `refusal` raises `model_refused` and gives the model a
    /// `system` item (`core/provider.md`, "Stop reasons").
    fn finish(
        &mut self,
        step_id: Seq,
        start: Timestamp,
        outcome: Outcome,
        output: StepOutput,
        events: Vec<NewEvent>,
        pause: Option<(PauseBy, String)>,
    ) -> Result<Ran> {
        let completed =
            StepCompleted { outcome, output, duration_ms: self.since(start), verified: false };
        let done = self.event(EventKind::StepCompleted(completed.clone()), StepLink::Of(step_id));
        let alert = match &pause {
            Some((PauseBy::Agentd, reason)) => Some(AlertRaised::paused(reason)),
            _ => None,
        };
        // `core/inbox.md`, system items: a response cut at `max_tokens`.
        let cut = matches!(&completed.output, StepOutput::Model(r) if r.stop_reason == StopReason::MaxTokens)
            .then(|| crate::inbox::text::max_tokens(self.def.max_tokens));
        // `core/provider.md`, "Stop reasons": the model's own refusal is not
        // a silent end: the operator gets an alert, the model a system item.
        let refused = match &completed.output {
            StepOutput::Model(r) if r.stop_reason == StopReason::Refusal => {
                Some(AlertRaised::model_refused(step_id, r.upstream.as_deref()))
            }
            _ => None,
        };
        self.write(|s| {
            s.transaction(|tx| {
                for e in events {
                    tx.append(e)?;
                }
                let done_seq = tx.append(done)?;
                if let Some(body) = cut {
                    tx.receive_system(done_seq, body)?;
                }
                if let Some(alert) = &refused {
                    tx.receive_system(done_seq, crate::inbox::text::model_refused())?;
                    tx.raise(alert)?;
                }
                if let Some((by, reason)) = pause {
                    tx.append(NewEvent::new(EventKind::AgentPaused(AgentPaused { by, reason })))?;
                }
                if let Some(alert) = &alert {
                    tx.raise(alert)?;
                }
                Ok(())
            })
        })?;
        if let Some(alert) = &alert {
            (self.stderr)(&alert.line());
        }
        if let Some(alert) = &refused {
            (self.stderr)(&alert.line());
        }
        Ok(Ran { step_id, completed })
    }
}
