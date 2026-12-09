//! agentd's channel adapters (`agentd/channels/`). Each implements
//! [`daffy_core::channels::Channel`] and passes its contract suite.

pub mod cli;
pub mod dashboard;
pub mod link;
pub mod slack;
