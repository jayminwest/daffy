//! Tool steps: `run_parallel`, and one attempt of a tool step.

use super::{Ran, Runner, ToolRequest, text};
use crate::codemode::Journal;
use crate::hooks::StepInfo;
use crate::log::payloads::{
    AgentPaused, FileView, Outcome, PauseBy, StepCompleted, StepKind, StepOutput, StepStarted,
    ToolOutput,
};
use crate::log::{Caps, EventKind, NewEvent, Result, StepLink};
use crate::timefmt;
use crate::tools::{Ended, Image, Output, StepCtx, ToolError, VerifyResult};
use crate::{Seq, Timestamp, failpoint};

/// How a tool step ends, before its text is capped and stored.
struct End {
    outcome: Outcome,
    text: String,
    view: Option<FileView>,
    /// The image of a `read` of an image file: stored as a blob (`core/log.md`,
    /// "Blobs", rule 9).
    image: Option<Image>,
    blocked_by: Option<String>,
    /// fleetd's reason of a refused effect: the agent pauses by `Fleetd` in
    /// the `step_completed` transaction.
    pause: Option<String>,
    /// Events that commit before `step_completed` (hook verdicts).
    events: Vec<NewEvent>,
    /// Whether the effect ran, so `files::observe` runs (step 6).
    observe: bool,
    /// The outcome came from a verify check (recovery).
    verified: bool,
}

impl End {
    fn early(outcome: Outcome, text: String) -> Self {
        Self {
            outcome,
            text,
            view: None,
            image: None,
            blocked_by: None,
            pause: None,
            events: Vec::new(),
            observe: false,
            verified: false,
        }
    }
}

/// The result of one effect.
type Effect = std::result::Result<Output, Ended>;

/// One attempt that passed steps 1-3 and waits for its effect.
struct Ready {
    index: usize,
    step_id: Seq,
    attempt: u32,
}

fn info(call: &ToolRequest) -> StepInfo {
    StepInfo::Tool { name: call.name.clone(), input: call.input.clone() }
}

impl Runner<'_> {
    /// One step per call, each with its own events; the results in call
    /// order (`core/step.md`, `run_parallel`). Every `step_started` commits
    /// before any effect starts. The effects run at the same time, at most
    /// `loop.max_parallel` at once, except a tool that runs alone
    /// ([`Runner::effects`]). Each step then completes in its own
    /// transaction, in call order.
    ///
    /// # Errors
    ///
    /// Log failures, and a full-output file that cannot be written. The
    /// steps that did not complete stay in flight; recovery handles them.
    pub fn run_parallel(&mut self, calls: &[ToolRequest]) -> Result<Vec<Ran>> {
        let start = self.clock.now();
        let started: Vec<NewEvent> = calls
            .iter()
            .map(|c| self.event(EventKind::StepStarted(self.started(c, 1)), StepLink::This))
            .collect();
        let ids = self.write(|s| s.append_all(started))?;
        let attempts: Vec<(Seq, u32, Timestamp)> =
            ids.into_iter().map(|id| (id, 1, start)).collect();
        self.attempts(calls, &attempts)
    }

    /// A tool step's `step_started` for `attempt`, with the policy of the
    /// call (`Registry::policy`).
    fn started(&self, call: &ToolRequest, attempt: u32) -> StepStarted {
        StepStarted {
            kind: StepKind::Tool { name: call.name.clone(), call: call.call.clone() },
            input: call.input.clone(),
            policy: self.registry.policy(&call.name, &call.input),
            attempt,
        }
    }

    /// Reruns the in-flight tool step `step_id` as `attempt`: a new
    /// `step_started` with the same `step_id`, then steps 2-7. For
    /// `recover()`.
    pub(super) fn rerun_tool(
        &mut self,
        step_id: Seq,
        attempt: u32,
        call: &ToolRequest,
    ) -> Result<Ran> {
        let start = self.clock.now();
        let started =
            self.event(EventKind::StepStarted(self.started(call, attempt)), StepLink::Of(step_id));
        self.write(|s| s.append(started))?;
        let mut ran = self.attempts(std::slice::from_ref(call), &[(step_id, attempt, start)])?;
        Ok(ran.remove(0))
    }

    /// Recovery's verify check of the in-flight step `step_id`, with the
    /// step's idempotency key (its `step_id` in `StepCtx`). A tool this
    /// binary lacks, or a check that panics, cannot tell.
    pub(super) fn verify_tool(
        &self,
        step_id: Seq,
        attempt: u32,
        call: &ToolRequest,
    ) -> VerifyResult {
        let Some(tool) = self.registry.get(&call.name) else { return VerifyResult::CannotTell };
        let ctx = StepCtx {
            step_id,
            attempt,
            workdir: self.def.tools.workdir.as_path(),
            clock: self.clock,
            files: self.files,
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tool.verify(&call.input, &ctx)))
            .unwrap_or(VerifyResult::CannotTell)
    }

    /// Completes the in-flight step `step_id` with the output of a verify
    /// check that says it happened: `post_step` hooks, `files::observe`,
    /// and `step_completed{Ok, verified: true}`.
    ///
    /// # Errors
    ///
    /// As [`Runner::run_parallel`].
    pub(super) fn complete_verified(
        &mut self,
        step_id: Seq,
        attempt: u32,
        call: &ToolRequest,
        output: Output,
    ) -> Result<Ran> {
        let start = self.clock.now();
        let mut end = self.after(step_id, attempt, call, Ok(output));
        end.verified = true;
        self.complete(step_id, &call.name, start, end)
    }

    /// Steps 2-7 of each call, whose `step_started` (`step_id`, `attempt`,
    /// start time) is committed.
    fn attempts(
        &mut self,
        calls: &[ToolRequest],
        started: &[(Seq, u32, Timestamp)],
    ) -> Result<Vec<Ran>> {
        let mut ends: Vec<Option<End>> = Vec::with_capacity(calls.len());
        let mut ready = Vec::new();
        for (index, (call, &(step_id, attempt, _))) in calls.iter().zip(started).enumerate() {
            let end = self.gate(step_id, attempt, call)?;
            if end.is_none() {
                ready.push(Ready { index, step_id, attempt });
            }
            ends.push(end);
        }
        let outputs = self.effects(calls, &ready);
        for (r, out) in ready.iter().zip(outputs) {
            ends[r.index] = Some(self.after(r.step_id, r.attempt, &calls[r.index], out));
        }
        let mut ran = Vec::with_capacity(calls.len());
        // Every entry is set: by `gate`, or by `after` for a ready call.
        for (index, (end, &(step_id, _, start))) in
            ends.into_iter().flatten().zip(started).enumerate()
        {
            ran.push(self.complete(step_id, &calls[index].name, start, end)?);
        }
        Ok(ran)
    }

    /// Steps 2 and 3: `pre_step` hooks, permit, validate. `Some`: the step
    /// ends without an effect.
    fn gate(&mut self, step_id: Seq, attempt: u32, call: &ToolRequest) -> Result<Option<End>> {
        if let Some(gate) = self.pre_step(step_id, attempt, info(call))? {
            let hook = gate.hook.clone().unwrap_or_default();
            let mut end = End::early(Outcome::Blocked, text::blocked_by_hook(&hook, &gate.reason));
            end.blocked_by = Some(hook);
            end.events = self.verdicts(&gate, step_id);
            return Ok(Some(end));
        }
        let (now, zone) = (self.clock.now(), self.zone);
        let render = |ts| timefmt::both(ts, now, zone);
        let (fork, kind) = (self.fork(), self.kind());
        if let Err(t) = self.registry.permit(&call.name, fork, kind, self.enabled, &render) {
            return Ok(Some(End::early(Outcome::Revoked, t)));
        }
        if let Err(t) = self.registry.validate(&call.name, &call.input) {
            return Ok(Some(End::early(Outcome::Error, t)));
        }
        Ok(None)
    }

    /// Step 4 for every ready call, in call order: runs of calls at the same
    /// time, at most `loop.max_parallel` at once; a call whose tool runs
    /// [`alone`](crate::tools::Tool::alone) is a run of its own.
    fn effects(&self, calls: &[ToolRequest], ready: &[Ready]) -> Vec<Effect> {
        let width = usize::try_from(self.def.loop_.max_parallel.max(1)).unwrap_or(1);
        let alone = |r: &Ready| {
            self.registry.get(&calls[r.index].name).is_some_and(crate::tools::Tool::alone)
        };
        let mut out = Vec::with_capacity(ready.len());
        let mut start = 0;
        while start < ready.len() {
            let end = if alone(&ready[start]) {
                start + 1
            } else {
                let rest = ready[start..].iter().take(width).take_while(|r| !alone(r)).count();
                start + rest
            };
            out.extend(self.run_at_once(calls, &ready[start..end]));
            start = end;
        }
        out
    }

    /// The effects of `run`, each on its own thread; the outputs in order.
    fn run_at_once(&self, calls: &[ToolRequest], run: &[Ready]) -> Vec<Effect> {
        let (registry, workdir, clock, files) =
            (self.registry, self.def.tools.workdir.as_path(), self.clock, self.files);
        std::thread::scope(|s| {
            let handles: Vec<_> = run
                .iter()
                .map(|r| {
                    let call = &calls[r.index];
                    let policy = registry.policy(&call.name, &call.input);
                    let ctx =
                        StepCtx { step_id: r.step_id, attempt: r.attempt, workdir, clock, files };
                    s.spawn(move || {
                        failpoint::effect_starts(ctx.step_id, policy);
                        let out = match registry.get(&call.name) {
                            Some(tool) => tool.effect(&call.input, &ctx),
                            None => Err(Ended::Failed(ToolError(format!(
                                "tool {} does not exist",
                                call.name
                            )))),
                        };
                        failpoint::effect_ends(ctx.step_id, policy, out.is_ok());
                        out
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        Err(Ended::Failed(ToolError(
                            "the tool panicked; this is a bug in agentd".into(),
                        )))
                    })
                })
                .collect()
        })
    }

    /// Step 5: `post_step` hooks on the effect's output (ok or not). An
    /// effect that fleetd refused is `Blocked` by `fleetd` and pauses the
    /// agent (`core/step.md`, "Calls to fleetd"). The image survives only
    /// from an `Ok` effect that no hook replaced: every other outcome, and a
    /// `replace`, makes the result text (`core/tools.md`, "`read` of an
    /// image"). A `replace` gives the text the log stores; step 6 caps it
    /// before the model sees it.
    fn after(&self, step_id: Seq, attempt: u32, call: &ToolRequest, out: Effect) -> End {
        let (mut blocked_by, mut pause) = (None, None);
        let (outcome, text, view, image) = match out {
            Ok(o) => (Outcome::Ok, o.text, o.view, o.image),
            Err(Ended::Failed(e)) => (Outcome::Error, e.0, None, None),
            Err(Ended::Interrupted(text)) => (Outcome::Interrupted, text, None, None),
            Err(Ended::Refused { text, reason }) => {
                (blocked_by, pause) = (Some("fleetd".to_owned()), Some(reason));
                (Outcome::Blocked, text, None, None)
            }
        };
        let gate = self.post_step(step_id, attempt, info(call), text.clone());
        let events = self.verdicts(&gate, step_id);
        let (text, image) = match gate.output {
            Some(replaced) => (replaced, None),
            None => (text, image),
        };
        End {
            outcome,
            text,
            view,
            image,
            blocked_by,
            pause,
            events,
            observe: true,
            verified: false,
        }
    }

    /// Steps 6 and 7: cap the text (a cut `bash` result keeps its status line), then in one transaction the hook
    /// verdicts, `files::observe`, and `step_completed`. A `codemode` step's
    /// open gateway calls close first, `unknown`, in that transaction, however
    /// the step ended (codemode invariant 5): an effect that could not close
    /// them itself (it could not read its journal) leaves none open.
    fn complete(&mut self, step_id: Seq, tool: &str, start: Timestamp, end: End) -> Result<Ran> {
        let limits = &self.def.limits;
        let caps = Caps::new(limits);
        let shown = if tool == "bash" && end.blocked_by.is_none() {
            self.outputs.cap_step_keeping_last_line(step_id, &end.text, caps)?
        } else {
            self.outputs.cap_step(step_id, end.text, caps)?
        };
        let threshold = limits.blob_threshold;
        let duration_ms = self.since(start);
        let (files, source) = (self.files, self.source.clone());
        let (outcome, view, image, blocked_by, verified, pause) =
            (end.outcome, end.view, end.image, end.blocked_by, end.verified, end.pause);
        let completed = self.write(|s| {
            s.transaction(|tx| {
                for call in Journal::read(tx.db(), step_id)?.close() {
                    let kind = EventKind::GatewayCallCompleted(call);
                    tx.append(
                        NewEvent::new(kind).source(source.clone()).step(StepLink::Of(step_id)),
                    )?;
                }
                for e in end.events {
                    tx.append(e)?;
                }
                if end.observe {
                    files.observe(tx, step_id, view.as_ref())?;
                }
                let body = match &image {
                    Some(image) => tx.image_body(shown, image)?,
                    None => tx.output_body(shown, threshold)?,
                };
                let completed = StepCompleted {
                    outcome,
                    output: StepOutput::Tool(ToolOutput {
                        body,
                        is_error: outcome != Outcome::Ok,
                        view,
                        blocked_by,
                    }),
                    duration_ms,
                    verified,
                };
                tx.append(
                    NewEvent::new(EventKind::StepCompleted(completed.clone()))
                        .source(source)
                        .step(StepLink::Of(step_id)),
                )?;
                if let Some(reason) = pause {
                    let paused = AgentPaused { by: PauseBy::Fleetd, reason };
                    tx.append(NewEvent::new(EventKind::AgentPaused(paused)))?;
                }
                Ok(completed)
            })
        })?;
        Ok(Ran { step_id, completed })
    }
}
