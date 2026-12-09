//! [`ChildPath`]: who makes a call, as `x-daffy-agent` names it
//! (`core/children.md`, "Attribution"): `<agent>`, `<agent>/<name>`,
//! `<agent>/sub-<step_id>` or `<agent>/<name>/sub-<step_id>`.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::Kind;
use crate::Seq;
use crate::fleet::AgentName;

/// The prefix of a subsession's segment, `sub-<step_id>`.
const SUB: &str = "sub-";

/// The prefix of a subsession's systemd unit (`agentd/vm.md`): the unit is
/// `daffy-sub-<step_id>`, or `daffy-sub-<name>-<step_id>` under subagent
/// `<name>` ([`ChildPath::unit`]).
pub const SUB_UNIT: &str = "daffy-sub-";

/// Segments the dashboard routes after `/agents/<a>/children/`
/// (`fleetd/dashboard.md`): a subagent of one of these names would have
/// its pages shadowed.
pub const RESERVED: [&str; 2] = ["stream", "events"];

/// The forms a path can take, for error texts.
const FORMS: &str =
    "<agent>, <agent>/<name>, <agent>/sub-<step_id> or <agent>/<name>/sub-<step_id>";

/// An agent, a subagent of it, or a subsession of either. Depth is at most
/// three (A3), so no other form exists.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ChildPath {
    agent: AgentName,
    subagent: Option<String>,
    subsession: Option<Seq>,
}

/// A path or a name that cannot be one.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    /// Not one of the four forms.
    #[error("{given:?} is not an agent path: {problem}. Use {FORMS}")]
    Path { given: String, problem: String },
    /// A subagent name outside `[a-z0-9-]+`, one that reads as a
    /// subsession, or a [`RESERVED`] one.
    #[error(
        "{given:?} is not a subagent name. Use [a-z0-9-]+ that does not start with {SUB} and is \
         not stream or events, for example reviewer"
    )]
    Name { given: String },
    /// A child of a child that cannot start one (A3).
    #[error("{parent} cannot start a {kind}: {why}")]
    Depth { parent: String, kind: Kind, why: &'static str },
}

impl PathError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Path { .. } | Self::Name { .. } => "invalid",
            Self::Depth { .. } => "refused",
        }
    }
}

/// Checks a subagent's `<name>` (A24): `[a-z0-9-]+`, not `sub-…`, so
/// `<agent>/<name>` never reads as a subsession, and not [`RESERVED`], so
/// the dashboard can route its pages.
///
/// # Errors
///
/// [`PathError::Name`].
pub fn check_name(name: &str) -> Result<(), PathError> {
    let ok = AgentName::parse(name).is_ok() && !name.starts_with(SUB) && !RESERVED.contains(&name);
    if ok { Ok(()) } else { Err(PathError::Name { given: name.escape_debug().to_string() }) }
}

/// The step id of a `sub-<step_id>` segment, if it is one. Only the
/// canonical form counts (no sign, no leading zero), so each path has one
/// spelling.
fn step_of(segment: &str) -> Option<Seq> {
    let digits = segment.strip_prefix(SUB)?;
    let n: u64 = digits.parse().ok()?;
    (n > 0 && n.to_string() == digits).then_some(Seq(n))
}

impl ChildPath {
    /// The path of the VM's agent itself.
    #[must_use]
    pub fn agent(name: AgentName) -> Self {
        Self { agent: name, subagent: None, subsession: None }
    }

    /// Parses the wire form.
    ///
    /// # Errors
    ///
    /// [`PathError::Path`] naming the part that is wrong.
    pub fn parse(s: &str) -> Result<Self, PathError> {
        let bad =
            |problem: String| PathError::Path { given: s.escape_debug().to_string(), problem };
        let parts: Vec<&str> = s.split('/').collect();
        let agent = AgentName::parse(parts[0])
            .map_err(|_| bad(format!("{:?} is not an agent name", parts[0])))?;
        let path = Self::agent(agent);
        let name = |n: &str| check_name(n).map_err(|e| bad(e.to_string()));
        let sub = |n: &str| step_of(n).ok_or_else(|| bad(format!("{n:?} is not sub-<step_id>")));
        match parts[1..] {
            [] => Ok(path),
            [one] if one.starts_with(SUB) => Ok(Self { subsession: Some(sub(one)?), ..path }),
            [one] => {
                name(one)?;
                Ok(Self { subagent: Some(one.to_owned()), ..path })
            }
            [one, two] => {
                name(one)?;
                Ok(Self { subagent: Some(one.to_owned()), subsession: Some(sub(two)?), ..path })
            }
            _ => Err(bad("depth is at most three".into())),
        }
    }

    /// The path of a subagent `name` of this agent.
    ///
    /// # Errors
    ///
    /// [`PathError::Name`]; [`PathError::Depth`] when this is not an agent:
    /// only an agent starts subagents.
    pub fn subagent(&self, name: &str) -> Result<Self, PathError> {
        if self.kind() != Kind::Agent {
            let why = "only an agent starts subagents";
            return Err(PathError::Depth { parent: self.to_string(), kind: Kind::Subagent, why });
        }
        check_name(name)?;
        Ok(Self { subagent: Some(name.to_owned()), ..self.clone() })
    }

    /// The path of the subsession of spawn step `step_id` of this agent or
    /// subagent.
    ///
    /// # Errors
    ///
    /// [`PathError::Depth`] when this is a subsession: it starts nothing.
    pub fn subsession(&self, step_id: Seq) -> Result<Self, PathError> {
        if self.subsession.is_some() {
            let why = "a subsession starts nothing";
            return Err(PathError::Depth { parent: self.to_string(), kind: Kind::Subsession, why });
        }
        Ok(Self { subsession: Some(step_id), ..self.clone() })
    }

    /// The VM's agent.
    #[must_use]
    pub fn root(&self) -> &AgentName {
        &self.agent
    }

    /// What this path names.
    #[must_use]
    pub fn kind(&self) -> Kind {
        match (&self.subagent, self.subsession) {
            (_, Some(_)) => Kind::Subsession,
            (Some(_), None) => Kind::Subagent,
            (None, None) => Kind::Agent,
        }
    }

    /// The subagent of this path, if it is one or is under one.
    #[must_use]
    pub fn subagent_name(&self) -> Option<&str> {
        self.subagent.as_deref()
    }

    /// The spawn step of a subsession.
    #[must_use]
    pub fn step_id(&self) -> Option<Seq> {
        self.subsession
    }

    /// The systemd unit of a subsession: [`SUB_UNIT`], then `<name>-` under
    /// a subagent, then the step id. It holds the step id, so a rerun of
    /// the spawn cannot start a second unit. `None` for an agent or a
    /// subagent.
    #[must_use]
    pub fn unit(&self) -> Option<String> {
        let step = self.subsession?;
        Some(match &self.subagent {
            Some(name) => format!("{SUB_UNIT}{name}-{step}"),
            None => format!("{SUB_UNIT}{step}"),
        })
    }

    /// The parent of a child; `None` for an agent.
    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        match (&self.subagent, self.subsession) {
            (_, Some(_)) => Some(Self { subsession: None, ..self.clone() }),
            (Some(_), None) => Some(Self::agent(self.agent.clone())),
            (None, None) => None,
        }
    }

    /// Whether this is `ancestor` or one of its descendants: fleetd accepts
    /// a call only from the VM's agent or a descendant of it (invariant 8).
    #[must_use]
    pub fn is_within(&self, ancestor: &Self) -> bool {
        let mut at = Some(self.clone());
        while let Some(p) = at {
            if &p == ancestor {
                return true;
            }
            at = p.parent();
        }
        false
    }
}

impl fmt::Display for ChildPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.agent.as_str())?;
        if let Some(name) = &self.subagent {
            write!(f, "/{name}")?;
        }
        if let Some(step) = self.subsession {
            write!(f, "/{SUB}{step}")?;
        }
        Ok(())
    }
}

impl From<AgentName> for ChildPath {
    fn from(name: AgentName) -> Self {
        Self::agent(name)
    }
}

impl From<&AgentName> for ChildPath {
    fn from(name: &AgentName) -> Self {
        Self::agent(name.clone())
    }
}

impl From<&Self> for ChildPath {
    fn from(path: &Self) -> Self {
        path.clone()
    }
}

impl TryFrom<String> for ChildPath {
    type Error = PathError;

    fn try_from(s: String) -> Result<Self, PathError> {
        Self::parse(&s)
    }
}

impl From<ChildPath> for String {
    fn from(p: ChildPath) -> Self {
        p.to_string()
    }
}
