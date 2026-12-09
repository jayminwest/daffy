//! `GoIdle` and the sleep of an idle or paused agent (`agentd/loop.md`).

use std::time::Duration;

use daffy_core::compaction;
use daffy_core::hooks::{HookPoint, Subject, Verdict};
use daffy_core::inbox::{self, text};
use daffy_core::log::StepLink;
use daffy_core::log::payloads::CompactionReason;

use super::{Action, Agent, Facts, LoopError, POLL, Tick, lock, next};

impl Agent {
    /// `GoIdle` step 0: the `unsent_reply` check. Step 1: the `on_idle`
    /// hooks, once per idle. A `continue`
    /// commits its verdicts with its `system` item, which wakes the agent.
    /// At `hooks.idle_max_continues` the hooks are skipped and
    /// `idle_continue_cap` is raised. Step 2: the `Idle` compaction.
    pub(super) fn go_idle(&mut self) -> Result<Tick, LoopError> {
        let facts = Facts::of(&lock(&self.shared.store))?;
        let last = facts.last_step.as_ref().map(|l| l.step_id);
        if self.idled_after == Some(last) {
            return Ok(Tick::Wait);
        }
        self.idled_after = Some(last);
        self.unsent_reply()?;
        let subject = Subject::Idle { continues: facts.idle_continues };
        let gate = self.now.hooks.run_gate(HookPoint::OnIdle, &subject);
        let events = gate.events(StepLink::None);
        let continued = gate.verdict == Verdict::Continue;
        if events.is_empty() && gate.alert.is_none() {
            return self.idle_compaction();
        }
        let hook = gate.hook.clone().unwrap_or_default();
        self.shared.write(|s| {
            s.transaction(|tx| {
                let mut about = None;
                for (e, v) in events.into_iter().zip(&gate.verdicts) {
                    let seq = tx.append(e)?;
                    if v.verdict == Verdict::Continue {
                        about = Some(seq);
                    }
                }
                if let (true, Some(seq)) = (continued, about) {
                    tx.receive_system(seq, text::hook_continue(&hook, &gate.reason))?;
                }
                if let Some(alert) = &gate.alert {
                    tx.raise(alert)?;
                }
                Ok(())
            })
        })?;
        if let Some(alert) = &gate.alert {
            (self.shared.stderr)(&alert.line());
        }
        if continued { Ok(Tick::Continued) } else { self.idle_compaction() }
    }

    /// `GoIdle` step 0: a turn that answered a channel item with text and
    /// no `send` to it raises `unsent_reply` (`core/inbox.md`, "Unsent
    /// replies"). Its `system` item defers to the next turn. The log says
    /// whether it was raised, so a restart does not raise it again. A
    /// subsession never gets here: it ends at `GoIdle`, with its last text
    /// as its result.
    fn unsent_reply(&self) -> Result<(), LoopError> {
        let Some(alert) = inbox::unsent_reply(&lock(&self.shared.store))? else {
            return Ok(());
        };
        self.shared.write(|s| s.transaction(|tx| tx.raise(&alert)))?;
        (self.shared.stderr)(&alert.line());
        Ok(())
    }

    /// `GoIdle` step 2: a tail over `compaction.idle_min_tokens` compacts
    /// now, before the cache expires (R10); the loop then goes back to
    /// `next()`, which continues the fork. A context at
    /// `compaction.max_tokens` pauses instead, as in `next()`: the fork
    /// would have no room.
    fn idle_compaction(&self) -> Result<Tick, LoopError> {
        let (due, full) = {
            let store = lock(&self.shared.store);
            let def = &self.now.loaded.def;
            (compaction::idle_due(&store, def)?, next::at_max(&store, def)?)
        };
        if !due {
            return Ok(Tick::Wait);
        }
        if let Some((size, max)) = full {
            self.pause_full(size, max)?;
            return Ok(Tick::Did(Action::PauseFull { size, max }));
        }
        self.start_compaction(CompactionReason::Idle)?;
        Ok(Tick::Did(Action::Compact(CompactionReason::Idle)))
    }

    /// `GoIdle` step 3: sleeps until a wake (a new item, a resume, a
    /// `daffy compact`, a stop), the next timer, the ambient wake, or
    /// [`POLL`] (the definition file and a clock that jumps).
    pub(super) async fn wait(&self) -> Result<(), LoopError> {
        let next = {
            let store = lock(&self.shared.store);
            let ambient = self.now.loaded.def.channels.ambient_wake;
            let timer = inbox::next_fire(&store)?;
            let ambient = inbox::ambient_wake(&store, ambient)?;
            timer.into_iter().chain(ambient).min()
        };
        let now = self.clock.now();
        let until = next.map_or(POLL, |t| {
            let ms = u64::try_from(t.as_millis().saturating_sub(now.as_millis())).unwrap_or(0);
            Duration::from_millis(ms).min(POLL)
        });
        tokio::select! {
            () = self.shared.woken() => {}
            () = self.sleep.sleep(until) => {}
        }
        Ok(())
    }
}
