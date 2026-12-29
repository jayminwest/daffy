//! The inbound queue's feature (`fleetd/slack.md`, "Inbound queue"): the
//! table every channel that receives through fleetd fills, and the two
//! routes its agents poll.
//!
//! - Agent routes: `GET /v1/inbound`, `POST /v1/inbound/ack` ([`routes`]).
//! - [`wake`]: the one wake of the long-polls. Every feature that queues a
//!   row (Slack's events, the dashboard's send box, a procedure's notice,
//!   later chat) calls it after its transaction commits.
//!
//! The queue is no channel's: it serves a fleet with no channel mounted at
//! all, and each row names its own family (`slack`, `dashboard`,
//! `procedure`). The rules are `daffy_core::fleet::inbound`'s; this module
//! is the IO around them. Its schema runs after `slack`'s
//! ([`crate::features::FEATURES`]), whose migration 1 still creates the
//! table: the queue's is `CREATE TABLE IF NOT EXISTS`, so a `fleet.db` that
//! ran Slack's keeps every unacked row.

mod routes;

use std::sync::Arc;

use axum::Router;
use axum::routing::{get, post};
use tokio::sync::Notify;

use crate::{Feature, Fleet, Parts, no_recover};

pub const FEATURE: Feature = Feature {
    schema: daffy_core::fleet::inbound::SCHEMA,
    recover: no_recover,
    mount,
};

/// The long-polls' wake ([`Fleet::shared`]): one per fleetd, shared by every
/// feature that queues a row and by the polls.
#[derive(Default)]
pub(crate) struct Wake(Notify);

/// The fleet's queue wake.
pub(crate) fn shared(fleet: &Fleet) -> Arc<Wake> {
    fleet.shared(Wake::default)
}

/// Wakes the long-polls, after a transaction that queued a row committed.
pub(crate) fn wake(fleet: &Fleet) {
    shared(fleet).0.notify_waiters();
}

fn mount(fleet: &Fleet) -> Parts {
    let routes = Router::new()
        .route("/inbound", get(routes::poll))
        .route("/inbound/ack", post(routes::ack))
        .with_state(fleet.clone());
    Parts::new().agent(routes)
}
