//! Whose pages ([`Subject`]) and which page ([`Primitive`]):
//! `fleetd/dashboard.md`, "Primitive pages" and "Child pages".

use std::path::{Path, PathBuf};

use crate::children::{ChildPath, Kind};
use crate::fleet::AgentName;
use crate::procedure::attribution::{RunPath, is_run_name};
use crate::replica;

/// The agent or child whose pages these are. A child's pages read its own
/// replica and its own path's rows (V3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    /// The agent, or the agent the child is under.
    pub agent: AgentName,
    /// The child's whole path (`pm/lead`, `pm/sub-40`,
    /// `pm/lead/sub-7`); `None` for the agent itself.
    pub child: Option<ChildPath>,
}

impl Subject {
    /// The pages of `path`: an agent's, or a child's.
    #[must_use]
    pub fn of(path: ChildPath) -> Self {
        let agent = path.root().clone();
        let child = (path.kind() != Kind::Agent).then_some(path);
        Self { agent, child }
    }

    /// The pages of a procedure run's agent call `p` (`fleetd/dashboard.md`,
    /// "Procedures (M10)"). agentd makes a call's log whole as a
    /// subagent's, under the run's reserved agent name `run-<id>`, so the
    /// reads of a child's pages read `run-<id>/c<n>-<k>` as they are.
    /// `None` for a script's path.
    #[must_use]
    pub fn call(p: &RunPath) -> Option<Self> {
        match p {
            RunPath::Call { .. } => ChildPath::parse(&p.to_string()).ok().map(Self::of),
            RunPath::Script(_) => None,
        }
    }

    /// The run's agent call these pages are of; `None` for an agent's
    /// and a child's.
    #[must_use]
    pub fn run_call(&self) -> Option<RunPath> {
        let child = self.child.as_ref().filter(|_| is_run_name(self.agent.as_str()))?;
        RunPath::parse(&child.to_string()).filter(|p| matches!(p, RunPath::Call { .. }))
    }

    /// The `model_calls` and `gateway_calls` key: `pm`, `pm/lead`,
    /// `pm/sub-40`.
    #[must_use]
    pub fn path(&self) -> ChildPath {
        self.child.clone().unwrap_or_else(|| ChildPath::from(&self.agent))
    }

    /// An agent, a subagent or a subsession.
    #[must_use]
    pub fn kind(&self) -> Kind {
        self.child.as_ref().map_or(Kind::Agent, ChildPath::kind)
    }

    /// Its replica file in fleetd's data directory `data`.
    #[must_use]
    pub fn replica(&self, data: &Path) -> PathBuf {
        replica::file(data, &self.path().to_string())
    }
}

/// One of the five primitives an agent is shown as (V1), in the order of
/// the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Primitive {
    Context,
    Model,
    Trigger,
    Tools,
    Harness,
}

impl Primitive {
    /// Every primitive, in the order of the menu.
    pub const ALL: [Self; 5] =
        [Self::Context, Self::Model, Self::Trigger, Self::Tools, Self::Harness];

    /// Its page's path segment: `/agents/<a>/<segment>`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Context => "context",
            Self::Model => "model",
            Self::Trigger => "trigger",
            Self::Tools => "tools",
            Self::Harness => "harness",
        }
    }

    /// Its name in the menu and the tables.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Context => "Context",
            Self::Model => "Model",
            Self::Trigger => "Trigger",
            Self::Tools => "Tools",
            Self::Harness => "Harness",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_call_is_a_subject_of_its_own_replica_and_an_agent_or_child_is_none() {
        for raw in ["run-7/c2-1", "run-7/e3-c2-4"] {
            let p = RunPath::parse(raw).unwrap();
            let s = Subject::call(&p).unwrap();
            assert_eq!(s.path().to_string(), raw);
            assert_eq!(s.agent.as_str(), "run-7");
            assert_eq!(s.run_call(), Some(p));
        }
        assert_eq!(Subject::call(&RunPath::parse("run-7").unwrap()), None);
        for raw in ["pm", "pm/lead", "pm/sub-40", "pm/c2-1"] {
            assert_eq!(Subject::of(ChildPath::parse(raw).unwrap()).run_call(), None, "{raw}");
        }
    }
}
