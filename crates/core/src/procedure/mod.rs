//! A procedure (`core/procedure.md`): one JS file, a literal `meta` header
//! that fleetd reads without running code, then a script of agent calls,
//! steps and gateway calls, each journaled.
//!
//! - [`parse`]: the header and its meta fields, with no JS runtime (K1).
//! - [`check_script`]: compile the file as a module and check its
//!   default export, in the sandbox's engine, running none of it.
//! - [`journal`], [`runs`]: the journal and the replay decision.
//! - [`attribution`]: a run's paths and the check of its model and
//!   gateway calls.
//! - [`next_fire`]: a schedule entry's next fire, in its time zone.

pub mod attribution;
pub mod call;
mod cron;
mod fields;
mod file;
pub mod journal;
pub mod literal;
mod meta;
pub mod passes;
pub mod runs;
mod script;
pub mod vms;
pub mod wire;

pub use call::{Opts, call_definition};
pub use cron::{Cron, next_fire};
pub use file::{Procedure, parse};
pub use journal::{decide, fork};
pub use meta::{
    FLEET_KINDS, FleetTrigger, Limits, MAX_NAME, Meta, MetaError, Notify, OnLost, Schedule,
    SlackTrigger, Target, Trigger, Vm, is_name, render,
};
pub use script::{SCRIPT, check_script};

#[cfg(test)]
mod tests;
