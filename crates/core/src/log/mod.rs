//! The log (`spec/core/log.md`): the append-only record of everything that
//! happens to one agent, in one SQLite DB per agent.
//!
//! Startup order (`agentd/startup.md`): [`Lock::acquire`], [`Store::open`],
//! [`Store::check_integrity`], [`Store::check_versions`], [`Store::migrate`].
//! Nothing appends before the checks pass.
//!
//! Extension points for later modules:
//!
//! - [`Projection`]: a table derived from the log, updated in the transaction
//!   of each event ([`Store::add_projection`]).
//! - [`Store::transaction`]: append events and write other tables (blobs) in
//!   one transaction through [`Tx::db`].
//! - [`kinds`]: a new payload version adds an [`Upcast`] step.
//!
//! Tool output ("Blobs"): [`Outputs::cap_step`] caps a tool result, then
//! [`Tx::output_body`] stores it in the `step_completed` transaction;
//! [`Store::get_blob`] reads it; [`Tx::gc_blobs`] and [`Outputs::gc`] delete it.
//!
//! Startup step 6 is [`Store::open_projections`]: it rebuilds the projections
//! whose version changed, and only those. [`fts`] is the built-in search
//! index. Alerts: [`Tx::raise`] / [`Store::raise`]; `check_disk` is
//! [`DiskCheck`].
//!
//! Replication (`agentd/replication.md`): [`Row`] is a stored row and its
//! hash; [`Store::rows`] reads them, [`Tx::insert_row`] writes them into a
//! replica. [`Store::purge`] rewrites payloads with [`Tx::rewrite`].

mod alerts;
mod blobs;
mod disk;
mod error;
pub mod fts;
mod kinds;
mod lock;
mod outputs;
pub mod payloads;
mod projection;
mod purge;
mod row;
mod schema;
mod source;
mod store;
mod system;

pub(crate) use alerts::utc;
pub use disk::{ALERT_EVERY, CHECK_EVERY, DiskCheck, DiskSpace, Measure};
pub use error::{LogError, Result};
pub use kinds::{EventKind, KindGroup, UPCASTS, Upcast, UpcastError, UpcastFn, can_read, upcast};
pub use lock::Lock;
pub use outputs::{CapUnit, Caps, Cut, Outputs, cut, marker};
pub use projection::Projection;
pub use purge::{PURGED, PurgeError};
pub(crate) use row::row_on;
pub use row::{Restored, Row, purged_seqs};
pub use schema::{MIGRATIONS, PRAGMAS};
pub use source::{ITEM_FAMILIES, Source};
pub(crate) use store::read_on;
pub use store::{Store, Tx};

use crate::{Seq, Timestamp};

/// One row of the log, with its payload upcast to the current type.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub seq: Seq,
    /// Wall clock at append. Information, not order.
    pub ts: Timestamp,
    pub kind: EventKind,
    pub source: Source,
    /// The step this event belongs to, if any. Never after `seq`.
    pub step_id: Option<Seq>,
}

/// An event to append. The log sets `seq` and `ts`.
#[derive(Debug, Clone, PartialEq)]
pub struct NewEvent {
    pub kind: EventKind,
    pub source: Source,
    pub step: StepLink,
}

/// How an appended event sets its `step_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepLink {
    /// Not part of a step.
    None,
    /// The `step_started` that opens a new step: `step_id = seq`.
    This,
    /// Part of the step with this `step_id`.
    Of(Seq),
}

impl NewEvent {
    /// An event that agentd writes for itself: source `agentd`, no step.
    #[must_use]
    pub fn new(kind: EventKind) -> Self {
        Self { kind, source: Source::agentd(), step: StepLink::None }
    }

    /// The same event with `source`.
    #[must_use]
    pub fn source(self, source: Source) -> Self {
        Self { source, ..self }
    }

    /// The same event as part of a step.
    #[must_use]
    pub fn step(self, step: StepLink) -> Self {
        Self { step, ..self }
    }
}

/// The `agent` row, written once by `agentd init`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Agent {
    pub name: String,
    /// 1 at init; +1 per restore.
    pub epoch: u64,
    pub created_at: Timestamp,
    /// A child's parent path (`core/children.md`, "Attribution"); `None`
    /// for an agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

#[cfg(test)]
mod tests;
