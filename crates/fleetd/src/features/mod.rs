//! Every fleetd feature, one module each. To add one: write
//! `features/<name>.rs` (or `features/<name>/mod.rs`) with a
//! `pub const FEATURE: Feature`, then add its `mod` line and its entry
//! below (ARCHITECTURE.md, "Adding a fleetd feature").
//!
//! `auth` is no feature: it is the layer in front of port 8000 (mounted by
//! `http::private`), and has no table or route of its own.
//!
//! Each feature's migrations are counted on their own, so the order here
//! never changes a schema; it is the order of start step 3 and of mounting.

pub mod auth;
pub(crate) mod base;
pub(crate) mod chat;
pub(crate) mod dashboard;
pub mod definitions;
pub mod gateway;
pub(crate) mod git;
pub mod github;
pub(crate) mod inbound;
pub(crate) mod proc_caps;
pub(crate) mod proc_runner;
pub(crate) mod proc_triggers;
pub mod procedure_vms;
pub(crate) mod procedures;
pub(crate) mod proxy;
pub(crate) mod replication;
pub(crate) mod slack;
pub(crate) mod supervision;

use crate::Feature;

/// The features `fleetd` runs, in start order. One line each.
///
/// `slack` starts before `inbound`: its migration 1 creates the `inbound`
/// table, and the queue's schema (`CREATE TABLE IF NOT EXISTS`) adds nothing
/// where it ran. On an existing `fleet.db` the order never matters, since
/// each feature's migrations are counted on their own.
pub const FEATURES: &[Feature] = &[
    base::FEATURE,
    definitions::FEATURE,
    procedures::FEATURE,
    procedures::RUNS,
    proc_caps::FEATURE,
    replication::FEATURE,
    proxy::FEATURE,
    gateway::FEATURE,
    github::FEATURE,
    git::FEATURE,
    slack::FEATURE,
    inbound::FEATURE,
    chat::FEATURE,
    supervision::FEATURE,
    dashboard::FEATURE,
    procedure_vms::FEATURE,
    proc_runner::FEATURE,
    proc_runner::LOGS,
    proc_runner::schedule::FEATURE,
    proc_triggers::FEATURE,
];
