//! The inbox (`spec/core/inbox.md`): the single entry point for everything
//! that reaches an agent from outside its own steps. It decides when the
//! agent wakes and delivers pending items to the model in one envelope.
//!
//! - [`Inbox::receive`]: source check, dedupe (R15), body caps, `allow_from`,
//!   [`wake_policy`], the `on_receive` hooks, then one transaction.
//! - `system` items enter in their cause's transaction through
//!   [`Tx::receive_system`](crate::log::Tx::receive_system); their verdict is
//!   [`system_verdict`].
//! - [`Inbox::deliver`]: the next envelope, up to the caps. The loop appends
//!   it with the model step's `step_started`.
//! - Timers: [`set_timer`], [`cancel_timer`], [`Inbox::fire_due`],
//!   [`next_fire`]; the model's tools are [`add_tools`].
//! - [`unsent_reply`]: a turn that answered a channel item with text and
//!   no `send` to it gives the `unsent_reply` alert.
//! - [`Inbox::open`] gates `deliver` and `fire_due` until startup has
//!   recovered (R14).
//!
//! The `inbox` and `timers` tables are projections (built in to every
//! [`Store`]), so they always match the log.

mod envelope;
mod receive;
mod tables;
pub mod text;
mod timers;
mod tools;
mod unsent;
#[cfg(test)]
mod unsent_tests;

use crate::definition::Definition;
use crate::hooks::Hooks;
use crate::log::{ITEM_FAMILIES, LogError, Outputs, Store};
use crate::timefmt::{Zone, ZoneError};
use crate::{Seq, Timestamp};

pub use envelope::readable;
pub use receive::{AGENTS, system_verdict, wake_policy};
pub(crate) use tables::{InboxTable, TimersTable};
pub use tables::{Timer, TimerStatus, ambient_wake, find, pending, should_wake, timers};
pub use timers::{Cancel, cancel_timer, next_fire, next_occurrence, set_timer};
pub use tools::{Book, CancelTimer, ListTimers, SetTimer, TimerBook, add_tools};
pub use unsent::{REPLY_FAMILIES, unsent_reply};

/// Result alias for the inbox.
pub type Result<T, E = InboxError> = std::result::Result<T, E>;

/// An inbox failure. Each message names the fix.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum InboxError {
    /// The source's family is not in the closed set, or its form is wrong.
    #[error(
        "source {given:?} is not an inbox source. Use <family> or <family>:<detail> with a family in: {}",
        ITEM_FAMILIES.join(", ")
    )]
    UnknownSource { given: String },
    /// A `system` item came through `receive`.
    #[error(
        "a system item enters in its cause's transaction. Call Tx::receive_system after you append the event"
    )]
    SystemSource,
    /// The source set no dedupe key.
    #[error(
        "item from {given} has no dedupe key. Every source family must set one (core/channels.md)"
    )]
    NoDedupeKey { given: String },
    /// `deliver` or `fire_due` before [`Inbox::open`] (R14).
    #[error("the inbox is not open: {what} waits until startup calls Inbox::open after recover()")]
    NotOpen { what: &'static str },
    /// `cancel_timer` of a timer that does not exist.
    #[error("timer {timer} does not exist. Pending timers: {pending}")]
    NoTimer { timer: Seq, pending: String },
    #[error(transparent)]
    Zone(#[from] ZoneError),
    #[error(transparent)]
    Log(#[from] LogError),
}

impl InboxError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownSource { .. } | Self::SystemSource | Self::NoDedupeKey { .. } => "invalid",
            Self::NotOpen { .. } => "not_open",
            Self::NoTimer { .. } => "not_found",
            Self::Zone(_) => "config",
            Self::Log(e) => e.code(),
        }
    }
}

/// The inbox of one agentd run. It holds only the full-body files and the
/// R14 gate; every other fact is in the log.
#[derive(Debug, Clone)]
pub struct Inbox {
    outputs: Outputs,
    open: bool,
}

impl Inbox {
    /// A closed inbox: `receive` works, `deliver` and `fire_due` refuse until
    /// [`Inbox::open`]. `outputs` takes the full body of a cut item.
    #[must_use]
    pub fn new(outputs: Outputs) -> Self {
        Self { outputs, open: false }
    }

    /// Called by startup after `recover()` returns and the projections are
    /// rebuilt (R14).
    pub fn open(&mut self) {
        self.open = true;
    }

    /// Whether [`Inbox::open`] ran.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    fn gate(&self, what: &'static str) -> Result<()> {
        if self.open { Ok(()) } else { Err(InboxError::NotOpen { what }) }
    }

    /// Fires every pending timer with `fire_at <= now`: one `timer` item per
    /// timer through [`Inbox::receive`]. Returns the items' seqs.
    ///
    /// # Errors
    ///
    /// [`InboxError::NotOpen`] before [`Inbox::open`]; an unknown
    /// `timezone`; log failures.
    pub fn fire_due(
        &self,
        store: &mut Store,
        def: &Definition,
        hooks: &Hooks,
        now: Timestamp,
    ) -> Result<Vec<Seq>> {
        self.gate("fire_due")?;
        let zone = Zone::named(&def.timezone)?;
        let mut out = Vec::new();
        for item in timers::due(store, now, &zone)? {
            out.push(self.receive(store, def, hooks, item)?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
