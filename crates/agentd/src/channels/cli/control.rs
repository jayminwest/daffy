//! [`Control`]: the writes the control socket asks of the agent loop
//! (`pause`, `resume`, `compact`, `purge`). The socket server never holds the
//! writer's [`Store`]; it calls this trait from a blocking task. The loop
//! (`agentd/loop.md`, "Writer") implements it by sending each request to its
//! writer task. [`StoreControl`] is the direct form over a shared store.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use daffy_core::children::Kind;
use daffy_core::compaction;
use daffy_core::context::Render;
use daffy_core::control::{self, Paused, PurgeError, Purged};
use daffy_core::log::payloads::{AgentPaused, AgentResumed, PauseBy};
use daffy_core::log::{EventKind, LogError, NewEvent, Store};
use daffy_core::timefmt::{self, Zone};
use daffy_core::{Clock, Seq, Timestamp};

/// A control request that failed. Each message names the fix.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ControlError {
    /// `pause` on a paused agent.
    #[error("already paused by {by} since {since}: {reason}")]
    AlreadyPaused { by: String, since: String, reason: String },
    /// `link_hold` on an agent with no parent.
    #[error("this agent has no parent: only a subagent's parent pauses it")]
    NoParent,
    /// `resume` on an agent that is not paused.
    #[error("not paused")]
    NotPaused,
    /// `compact --emergency` on an agent that is not paused.
    #[error("an emergency compaction needs a paused agent")]
    NeedsPause,
    /// agentd has not put a definition in effect yet (startup).
    #[error("agentd is starting")]
    Starting,
    /// A `purge` that changed nothing.
    #[error(transparent)]
    Purge(#[from] PurgeError),
    #[error(transparent)]
    Log(#[from] LogError),
}

impl ControlError {
    /// Stable code, one of the CLI contract's (`cli.md`). Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::AlreadyPaused { .. } | Self::NotPaused | Self::NeedsPause => "conflict",
            Self::Starting => "unavailable",
            Self::NoParent => "not_allowed",
            Self::Purge(e) => e.code(),
            Self::Log(e) => e.code(),
        }
    }

    /// What to do.
    #[must_use]
    pub fn hint(&self) -> Option<String> {
        match self {
            Self::AlreadyPaused { .. } => Some("run 'daffy resume' first".into()),
            Self::NotPaused => Some("run 'daffy status' to see what the agent does".into()),
            Self::NeedsPause => Some("run 'daffy pause' first".into()),
            Self::Starting => Some("try again in a moment".into()),
            Self::NoParent => None,
            Self::Purge(e) => e.hint(),
            Self::Log(e) => e.hint().map(str::to_owned),
        }
    }

    /// The error for `pause` while `p` is in effect, with times in `zone`.
    #[must_use]
    pub fn already(p: &Paused, zone: &Zone) -> Self {
        Self::AlreadyPaused {
            by: by_name(p.by).to_owned(),
            since: timefmt::clock(p.since, zone),
            reason: p.reason.clone(),
        }
    }
}

/// The wire name of `by`.
#[must_use]
pub fn by_name(by: PauseBy) -> &'static str {
    match by {
        PauseBy::Operator => "operator",
        PauseBy::Fleetd => "fleetd",
        PauseBy::Agentd => "agentd",
        PauseBy::Parent => "parent",
    }
}

/// The control requests the loop serves. Each returns after its event
/// commits, with that event's seq.
pub trait Control: Send + Sync {
    /// Appends `agent_paused{by: Operator, reason}`.
    ///
    /// # Errors
    ///
    /// [`ControlError::AlreadyPaused`]; log failures.
    fn pause(&self, reason: &str) -> Result<Seq, ControlError>;

    /// Appends `agent_resumed{by: Operator}`.
    ///
    /// # Errors
    ///
    /// [`ControlError::NotPaused`]; log failures.
    fn resume(&self) -> Result<Seq, ControlError>;

    /// `emergency: false`: an `Operator` compaction at the next boundary
    /// (the request is not durable: a restart drops it); the answer is the
    /// last committed seq. `true`: `compaction::emergency` on a paused
    /// agent; the answer is the new head.
    ///
    /// # Errors
    ///
    /// [`ControlError::NeedsPause`]; [`ControlError::Starting`]; log
    /// failures.
    fn compact(&self, emergency: bool, reason: &str) -> Result<Seq, ControlError>;

    /// `control::purge`: removes `needle` from every event before the head
    /// and appends `events_purged`.
    ///
    /// # Errors
    ///
    /// [`ControlError::Purge`]; log failures.
    fn purge(&self, needle: &str, reason: &str) -> Result<Purged, ControlError>;

    /// The cascade from the parent (`core/children.md`, "Cascade", A13):
    /// `control::apply_parent` in a subagent's log.
    ///
    /// # Errors
    ///
    /// [`ControlError::NoParent`]; log failures.
    fn link_hold(&self, paused: bool, reason: &str) -> Result<Seq, ControlError>;
}

/// [`Control`] over a shared [`Store`], like `channels::StoreInbox`. Each
/// request checks the pause state and appends under the store lock.
pub struct StoreControl {
    pub store: Arc<Mutex<Store>>,
    /// The definition's `timezone`, for messages.
    pub zone: Zone,
    /// The prefix of the definition in effect: what an emergency compaction
    /// stores. `None` while agentd starts.
    pub prefix: Option<Render>,
    /// Set by `compact` with no `emergency`; the loop's `should_compact`
    /// reads it and clears it when the compaction starts.
    pub requested: Arc<AtomicBool>,
    /// The time of an emergency compaction, for its handoff.
    pub clock: Arc<dyn Clock>,
}

impl StoreControl {
    fn with<T>(
        &self,
        f: impl FnOnce(&mut Store) -> Result<T, ControlError>,
    ) -> Result<T, ControlError> {
        let mut store = self
            .store
            .lock()
            .map_err(|_| LogError::Storage { detail: "the store lock is poisoned".into() })?;
        f(&mut store)
    }
}

impl Control for StoreControl {
    fn pause(&self, reason: &str) -> Result<Seq, ControlError> {
        self.with(|store| {
            if let Some(p) = control::paused(store)? {
                return Err(ControlError::already(&p, &self.zone));
            }
            let paused = AgentPaused { by: PauseBy::Operator, reason: reason.to_owned() };
            Ok(store.append(NewEvent::new(EventKind::AgentPaused(paused)))?)
        })
    }

    fn resume(&self) -> Result<Seq, ControlError> {
        self.with(|store| {
            if control::paused(store)?.is_none() {
                return Err(ControlError::NotPaused);
            }
            let resumed = AgentResumed { by: PauseBy::Operator };
            Ok(store.append(NewEvent::new(EventKind::AgentResumed(resumed)))?)
        })
    }

    fn compact(&self, emergency: bool, reason: &str) -> Result<Seq, ControlError> {
        self.with(|store| {
            if !emergency {
                self.requested.store(true, Ordering::SeqCst);
                return Ok(store.last()?.map_or(Seq(0), |e| e.seq));
            }
            if control::paused(store)?.is_none() {
                return Err(ControlError::NeedsPause);
            }
            let prefix = self.prefix.clone().ok_or(ControlError::Starting)?;
            let now = self.clock.now();
            let stderr = &mut crate::stderr::Stderr;
            Ok(compaction::emergency(store, prefix, reason, now, &self.zone, stderr)?)
        })
    }

    fn purge(&self, needle: &str, reason: &str) -> Result<Purged, ControlError> {
        self.with(|store| Ok(control::purge(store, needle, reason)?))
    }

    fn link_hold(&self, paused: bool, reason: &str) -> Result<Seq, ControlError> {
        self.with(|store| {
            if Kind::of(&store.agent()?.name) != Kind::Subagent {
                return Err(ControlError::NoParent);
            }
            Ok(control::apply_parent(store, paused, reason)?)
        })
    }
}

/// `since` of a pause, for `status`: `<absolute> (<relative>)`.
#[must_use]
pub fn since(p: &Paused, now: Timestamp, zone: &Zone) -> String {
    timefmt::both(p.since, now, zone)
}
