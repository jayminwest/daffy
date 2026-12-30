//! agentd's channel adapters (`agentd/channels/`). Each implements
//! [`daffy_core::channels::Channel`] and passes its contract suite.
//!
//! `inbound` is no adapter: it is the task that polls fleetd's queue for
//! every adapter of the queue, which registers a handler for its families
//! and its items.

pub mod cli;
pub mod dashboard;
pub(crate) mod inbound;
pub mod link;
pub mod slack;
pub mod web;
