//! The `dashboard` channel (`fleetd/dashboard.md`, "The dashboard
//! channel"): the operator writes on the agent's inbox page.
//!
//! - Inbound: the operator's messages come through fleetd's inbound queue,
//!   as the web channel's do. The shared inbound task polls the queue for
//!   both families (`crate::channels::inbound`), started at startup
//!   ([`Inbound::start`]); [`Channel::start`] starts it too.
//!   The item is `daffy_core::fleet::dashboard_channel::item`.
//! - Outbound: a `send` to `dashboard` has no effect outside the agent's
//!   log. The page reads the reply from the replica: the `send` step and its
//!   `step_completed`. `send` returns at once with the idempotency key as
//!   its `SentId`; `verify` says not happened, so recovery reruns it
//!   (policy `rerun`).

use std::sync::Arc;

use daffy_core::Timestamp;
use daffy_core::channels::{
    AdapterError, Address, Channel, IdemKey, InboxHandle, Outgoing, SentId, VerifyResult,
};
use daffy_core::fleet::dashboard_channel::{FAMILY, MAX_TEXT, meta_schema};
use serde_json::Value;

use super::inbound::Inbound;

/// Why the adapter cannot start without fleetd.
pub const NO_FLEETD: &str = "dashboard is in channels.enabled, but agentd has no --fleetd: dashboard messages come in only through fleetd";

/// The `dashboard` adapter.
pub struct DashboardChannel {
    /// Holds the inbound task of fleetd's queue.
    inbound: Arc<Inbound>,
}

impl DashboardChannel {
    /// The adapter; its inbound side is the shared task of fleetd's queue.
    #[must_use]
    pub(crate) fn new(inbound: Arc<Inbound>) -> Self {
        Self { inbound }
    }
}

impl Channel for DashboardChannel {
    fn family(&self) -> &'static str {
        FAMILY
    }

    fn start(&self, inbox: Arc<dyn InboxHandle>) -> Result<(), AdapterError> {
        if self.inbound.start(inbox) { Ok(()) } else { Err(AdapterError(NO_FLEETD.into())) }
    }

    fn send(&self, to: &Address, _msg: &Outgoing, key: &IdemKey) -> Result<SentId, AdapterError> {
        if to.detail().is_some() {
            return Err(AdapterError(format!(
                "{to}: the dashboard has no conversations or threads. Send to dashboard."
            )));
        }
        Ok(SentId(key.to_string()))
    }

    fn verify(&self, _to: &Address, _key: &IdemKey, _started: Option<Timestamp>) -> VerifyResult {
        VerifyResult::NotHappened
    }

    fn meta_schema(&self) -> Value {
        meta_schema()
    }

    fn max_text(&self) -> usize {
        MAX_TEXT
    }
}
