//! The actions of `next()`: load a definition, run tool calls, call the
//! model, pause at the turn limit.

use std::sync::Arc;

use daffy_core::channels::InboxHandle;
use daffy_core::context;
use daffy_core::inbox::text;
use daffy_core::log::payloads::{AgentPaused, AlertRaised, DefinitionLoaded, PauseBy};
use daffy_core::log::{EventKind, NewEvent, Source};
use daffy_core::provider::{estimate, serialize};
use daffy_core::step::{ModelRequest, Runner, ToolRequest};
use daffy_core::tools::Enabled;

use super::defined::{self, Defined, Parts};
use super::{Action, Agent, LoopError, Tick, lock};
use crate::definition::{self, Source as DefSource};

impl Agent {
    /// Runs `action`.
    pub(super) async fn act(&mut self, action: Action) -> Result<Tick, LoopError> {
        match action {
            Action::LoadDefinition => self.load_definition()?,
            Action::RunTools(ref calls) => self.run_tools(calls)?,
            Action::CallModel { turn_steps } => self.call_model(turn_steps).await?,
            Action::PauseTurn { steps, limit } => self.pause_turn(steps, limit)?,
            Action::PauseFull { size, max } => self.pause_full(size, max)?,
            Action::GoIdle => return self.go_idle(),
            Action::Sleep => return Ok(Tick::Wait),
            Action::Compact(reason) => self.start_compaction(reason)?,
            Action::ContinueFork => self.continue_fork().await?,
        }
        Ok(Tick::Did(action))
    }

    /// A step runner over the definition in effect, for the agent's own
    /// steps.
    pub(super) fn runner(&self) -> Runner<'_> {
        self.runner_of(Source::agentd())
    }

    /// A step runner over the definition in effect whose steps have `source`.
    pub(super) fn runner_of(&self, source: Source) -> Runner<'_> {
        Runner {
            store: &self.shared.store,
            def: &self.now.loaded.def,
            registry: &self.now.registry,
            enabled: &self.now.enabled,
            hooks: &self.now.hooks,
            files: self.tracker.as_ref(),
            outputs: &self.outputs,
            clock: self.clock.as_ref(),
            zone: &self.now.zone,
            provider: self.now.provider.as_ref(),
            sleep: self.sleep.as_ref(),
            source,
            stderr: &*self.shared.stderr,
        }
    }

    /// `LoadDefinition`: `definition_loaded` and its `system` item in one
    /// transaction, then the hooks, tools and channels of the new version.
    fn load_definition(&mut self) -> Result<(), LoopError> {
        let name = self.now.loaded.def.name.clone();
        let DefSource::Valid(loaded) = definition::read(&self.data, Some(&name), &self.env) else {
            return Ok(()); // Changed again since the boundary: the next one sees it.
        };
        let parts = Parts {
            store: &self.shared.store,
            router: &self.router,
            clock: &self.clock,
            home: &self.env.home,
            stderr: &self.shared.stderr,
            model: &self.model,
            effects: &self.effects,
            codemode: &self.codemode,
            signer: self.signer.as_ref(),
            fleetd: self.fleetd.as_deref(),
        };
        let mut new =
            Defined::new(*loaded, &parts, Enabled::default()).map_err(LoopError::Define)?;
        let body =
            text::definition_loaded(&new.loaded.version, &self.now.loaded.def, &new.loaded.def);
        let event =
            DefinitionLoaded { version: new.loaded.version.clone(), text: new.loaded.text.clone() };
        new.enabled = self.shared.write(|s| {
            s.transaction(|tx| {
                let seq = tx.append(NewEvent::new(EventKind::DefinitionLoaded(event)))?;
                if let Some(body) = body {
                    tx.receive_system(seq, body)?;
                }
                Ok(())
            })?;
            defined::enabled(s)
        })?;
        self.install(new);
        self.rejected = None;
        Ok(())
    }

    /// Puts `new` in effect for the loop and the tasks around it, and
    /// starts the inbound side of each channel it enables that has none
    /// yet (`core/channels.md`, `start_all()`): a sync that adds `web` or
    /// `dashboard` gets its inbound task without a restart.
    pub(crate) fn install(&mut self, new: Defined) {
        self.shared.set_current(new.current());
        self.router.load(&new.loaded.def);
        self.cli.load(&new.loaded.def);
        self.web.load(&new.loaded.def);
        self.now = new;
        let inbox: Arc<dyn InboxHandle> = self.shared.clone();
        if let Err(e) = self.router.start_all(&inbox, &["cli"]) {
            (self.shared.stderr)(&format!("agentd: cannot start a channel: {e}"));
        }
    }

    /// `RunTools`: every call, at most `loop.max_parallel` at once, results
    /// in call order. The tools block, so this worker thread is handed over
    /// to them while the runtime's other tasks move to other workers.
    fn run_tools(&self, calls: &[ToolRequest]) -> Result<(), LoopError> {
        tokio::task::block_in_place(|| self.runner().run_parallel(calls))?;
        Ok(())
    }

    /// `CallModel`: `deliver()` and the model's `step_started` commit in one
    /// transaction, then the call. The writer is locked only to read the
    /// context and to commit: items arrive during the call.
    async fn call_model(&self, turn_steps: u32) -> Result<(), LoopError> {
        let def = &self.now.loaded.def;
        let (request, delivered) = {
            let store = lock(&self.shared.store);
            let delivered = self.inbox.deliver(&store, def, self.clock.now())?;
            let next = delivered.iter().cloned().map(EventKind::InboxDelivered).collect();
            (context::build_with(&store, store.head()?, def.max_tokens, next)?, delivered)
        };
        let bytes = u64::try_from(serialize(&request, &def.provider).len()).unwrap_or(u64::MAX);
        let call = ModelRequest {
            request: &request,
            tokens: estimate(bytes, &def.provider),
            turn_steps,
            with: delivered
                .into_iter()
                .map(|d| NewEvent::new(EventKind::InboxDelivered(d)))
                .collect(),
        };
        // A pause or a stop ends a retry wait: the step stays in flight, and
        // the next boundary sees the signal (`core/step.md`, "Calls to
        // fleetd"). The step's next run reruns it with its own `step_id`.
        let _ = self.runner().run_model(call).await?;
        Ok(())
    }

    /// `limits.turn_steps` reached: pause by `Agentd` and raise `paused`.
    fn pause_turn(&self, steps: u32, limit: u32) -> Result<(), LoopError> {
        let reason = format!(
            "the turn has {steps} steps; limits.turn_steps is {limit}. Run 'daffy resume' to let it go on"
        );
        let alert = AlertRaised::paused(&reason);
        self.shared.write(|s| {
            s.transaction(|tx| {
                let paused = AgentPaused { by: PauseBy::Agentd, reason: reason.clone() };
                tx.append(NewEvent::new(EventKind::AgentPaused(paused)))?;
                tx.raise(&alert)
            })
        })?;
        (self.shared.stderr)(&alert.line());
        Ok(())
    }

    /// The context at `compaction.max_tokens`: pause by `Agentd`. A
    /// durable agent raises `paused` in the same transaction; the operator
    /// runs an emergency compaction (`core/compaction.md`, "Failure
    /// behavior"). A procedure call's pause ends the call failed with the
    /// reason, and raises no alert: the script gets the failure
    /// (`core/procedure.md`, "`agent(opts)`").
    pub(super) fn pause_full(&self, size: u64, max: u64) -> Result<(), LoopError> {
        let procedure = self.subsession.as_ref().is_some_and(|s| s.ending.procedure);
        let then = if procedure {
            "a procedure call compacts at compaction.compact_at only"
        } else {
            "a fork has no room. Run 'daffy compact --emergency' first"
        };
        let reason =
            format!("the context has {size} tokens, at compaction.max_tokens ({max}); {then}");
        let alert = (!procedure).then(|| AlertRaised::paused(&reason));
        self.shared.write(|s| {
            s.transaction(|tx| {
                let paused = AgentPaused { by: PauseBy::Agentd, reason: reason.clone() };
                tx.append(NewEvent::new(EventKind::AgentPaused(paused)))?;
                alert.as_ref().map_or(Ok(()), |a| tx.raise(a).map(drop))
            })
        })?;
        if let Some(alert) = &alert {
            (self.shared.stderr)(&alert.line());
        }
        Ok(())
    }
}
