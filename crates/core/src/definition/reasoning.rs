//! `reasoning` (`core/context.md`, "Config"): how hard the model reasons on
//! a step. The provider sends it as the request's effort level
//! (`core/provider.md`, "Request").

use std::fmt;

use serde::{Deserialize, Serialize};

use super::read::Reader;

/// The levels `reasoning` takes, lowest first: the values of the effort
/// level in the request shape daffy sends (`core/provider.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reasoning {
    Low,
    Medium,
    High,
    Max,
}

impl Reasoning {
    /// Every level, lowest first.
    pub const LEVELS: [Self; 4] = [Self::Low, Self::Medium, Self::High, Self::Max];

    /// The level as the provider names it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
        }
    }

    /// The level that `s` names.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::LEVELS.into_iter().find(|l| l.as_str() == s)
    }

    /// Every level, as the valid text of a [`FieldError`](super::FieldError).
    #[must_use]
    pub fn valid() -> String {
        let names: Vec<String> =
            Self::LEVELS.iter().map(|l| format!("\"{}\"", l.as_str())).collect();
        names.join(", ")
    }
}

impl fmt::Display for Reasoning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `reasoning` of a definition or a spawn input: one of
/// [`Reasoning::LEVELS`]. `None`: not set, and the provider's own default
/// applies.
pub(super) fn read(r: &mut Reader<'_>) -> Option<Reasoning> {
    let v = r.get("reasoning")?.clone();
    let level = v.as_str().and_then(Reasoning::parse);
    if level.is_none() {
        r.fail("reasoning", Some(&v), "is not a reasoning level", Reasoning::valid());
    }
    level
}
