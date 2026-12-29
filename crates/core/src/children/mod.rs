//! Children (`spec/core/children.md`): subsessions and subagents that an
//! agent starts on its own VM. The core holds the rules; agentd runs the
//! units, the files and the parent link.
//!
//! - [`ChildPath`]: the `x-daffy-agent` path of an agent or a child, and
//!   [`check_name`] for a subagent's `<name>` (A24).
//! - [`permit_child`], [`permit_send`], [`gateway_write`]: the "Permit"
//!   table, so depth stays at most three (A3).
//! - [`subset`]: a child's definition within its parent's (A9);
//!   [`tools_for`], [`model_for`] and [`reasoning_for`]: a subsession's
//!   tools, model and reasoning level from the spawn input.
//! - [`seed`]: the request prefix and the role block a subsession starts
//!   from ([`Seed`], the blob of `subsession_seeded`).
//! - [`result_item`]: the one `subsession:<step_id>` item, cut at
//!   `children.result_max` with the A22 marker ([`cut_tokens`]); [`lost`]:
//!   the subsessions that ended with no item.
//! - [`subagent`]: a subagent's definition ([`subagent::definition`]), the
//!   subagents of a log ([`subagent::subagents`]), and the items of the
//!   parent link ([`subagent::link_item`]).
//! - [`subsession`]: a subsession's own log: [`subsession::open`] writes
//!   its first events, and [`subsession::Summary`] reads what its end
//!   reports.

mod path;
mod permit;
mod result;
#[cfg(test)]
mod result_tests;
mod seed;
#[cfg(test)]
mod seed_tests;
pub mod subagent;
#[cfg(test)]
mod subagent_tests;
pub mod subsession;
#[cfg(test)]
mod subsession_tests;
mod subset;
#[cfg(test)]
mod subset_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod upstream_tests;

use std::fmt;

pub use crate::log::payloads::ChildContext;
pub use path::{ChildPath, PathError, SUB_UNIT, check_name};
pub use permit::{gateway_write, permit_child, permit_send};
pub use result::{End, Outcome, TokenCut, cut_tokens, lost, result_item};
pub use seed::{Seed, SeedError, Spawn, role_block, seed};
pub use subset::{model_for, reasoning_for, subset, tools_for};

/// What a log is: the VM's agent, or one of the two kinds of child (A1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The VM's agent.
    Agent,
    /// One task, then it ends; never resumed (A5).
    Subsession,
    /// Durable: a second agentd on the parent's VM (A4).
    Subagent,
}

impl Kind {
    /// The word in texts and paths.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Subsession => "subsession",
            Self::Subagent => "subagent",
        }
    }
}

impl Kind {
    /// The kind of the log whose `agent.name` (and definition `name`) is
    /// `name`: a child's is its path (`core/log.md`). A name that is not a
    /// path is an agent's.
    #[must_use]
    pub fn of(name: &str) -> Self {
        ChildPath::parse(name).map_or(Self::Agent, |p| p.kind())
    }
}

impl serde::Serialize for Kind {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
