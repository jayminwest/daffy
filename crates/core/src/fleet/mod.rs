//! fleetd's data (`spec/fleetd/supervision.md`, "Data"): `fleet.db`, its
//! migrations, fleetd's own log `fleet_events`, and the caller of an agent
//! request. The fleetd binary owns the IO around it (ports, socket, signals).
//!
//! Startup order (`fleetd/supervision.md`, "Start"): [`Lock::acquire`] on
//! [`LOCK`], [`FleetDb::open`], [`FleetDb::check_integrity`],
//! [`FleetDb::migrate`] with every feature's [`Schema`], then
//! [`FleetDb::append`] of [`FleetdStarted`].
//!
//! Extension points for fleetd features (definitions, replication, model
//! proxy, supervision, chat):
//!
//! - [`Schema`]: a feature's own migrations, applied in order and counted
//!   per feature, so features never share a migration list.
//! - [`FleetKind`]: a payload type of a `fleet_events` kind, defined in the
//!   feature's own file.
//! - [`auth`]: who may use port 8000 (agent API or dashboard).
//! - [`dashboard`]: the reads every dashboard page shares (the menu's counts).
//! - [`dashboard_channel`]: the `dashboard` channel's send, item and transcript.
//! - [`supervision`]: the kill switch, holds, commands, status and alerts.
//! - [`gateway`]: the tool gateway's backends, catalog, grants and calls.
//! - [`git`]: the agents' repo grants and the record of their pushes.
//! - [`machines`]: the machine registry and the Ed25519 `:8081` request
//!   auth (`fleetd/self-hosted.md`).
//! - [`FleetDb::transaction`]: a feature's tables and its `fleet_events`
//!   rows commit together (invariant 1: the event before the effect).
//!
//! [`Lock::acquire`]: crate::log::Lock::acquire

pub mod auth;
mod caller;
pub mod chat;
pub mod dashboard;
pub mod dashboard_channel;
mod db;
pub mod definitions;
mod error;
mod events;
pub mod gateway;
pub mod git;
pub mod inbound;
pub mod machines;
pub mod procedures;
mod schema;
pub mod supervision;
pub mod vm_driver;

pub use caller::{AgentName, CallerError, SOURCE_VM, caller};
pub use db::{FleetDb, FleetTx, Query};
pub use error::{FleetError, Result};
pub use events::{Actor, Alert, CommandQueued, FleetEvent, FleetKind, FleetdStarted};
pub use schema::{BASE, Schema};

/// The DB file in fleetd's data directory.
pub const DB: &str = "fleet.db";

/// The `flock` file: one fleetd per data directory.
pub const LOCK: &str = "fleetd.lock";

/// The control socket for `daffy` on the fleet VM.
pub const SOCKET: &str = "fleetd.sock";

#[cfg(test)]
mod tests;
