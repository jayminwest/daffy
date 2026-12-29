//! [`Source`]: where an event or inbox item came from (glossary: source).

use std::fmt;

use serde::{Deserialize, Serialize};

/// The closed set of inbox item families (`core/inbox.md`, "Sources"): the
/// channel families, then the internal families. A new family is code.
///
/// `app` is not a family: an `app_event` lives in an app's own replica
/// (`core/log.md`, "App events") and never enters an agent's inbox, so it
/// has no dedupe key, no `meta` schema and no reply address.
pub const ITEM_FAMILIES: &[&str] = &[
    "cli",
    "agent",
    "slack",
    "dashboard",
    "timer",
    "system",
    "tool",
    "subsession",
    "subagent",
    "parent",
    "procedure",
];

/// `<family>` or `<family>:<detail>`, for example `agentd`, `slack:#daffy`,
/// `compaction:12`. The log stores any source; `core/inbox.md` checks that an
/// item's family is in its closed set.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Source(String);

impl Source {
    /// The source of an event that agentd writes for itself.
    pub const AGENTD: &str = "agentd";

    /// A source from its wire form.
    #[must_use]
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    /// The source `agentd`.
    #[must_use]
    pub fn agentd() -> Self {
        Self::new(Self::AGENTD)
    }

    /// The wire form.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The part before the first `:`.
    #[must_use]
    pub fn family(&self) -> &str {
        self.0.split_once(':').map_or(&self.0, |(f, _)| f)
    }

    /// Whether this is an inbox item source (`core/inbox.md`, "Sources"):
    /// `<family>` or `<family>:<detail>` with a family in [`ITEM_FAMILIES`]
    /// and, after a `:`, a detail that is not empty.
    #[must_use]
    pub fn is_item(&self) -> bool {
        ITEM_FAMILIES.contains(&self.family()) && self.detail().is_none_or(|d| !d.is_empty())
    }

    /// The part after the first `:`, if any.
    #[must_use]
    pub fn detail(&self) -> Option<&str> {
        self.0.split_once(':').map(|(_, d)| d)
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_family_and_detail_at_the_first_colon() {
        let s = Source::new("slack:#daffy/1712.33");
        assert_eq!((s.family(), s.detail()), ("slack", Some("#daffy/1712.33")));
        let a = Source::agentd();
        assert_eq!((a.family(), a.detail()), ("agentd", None));
        assert_eq!(a.to_string(), "agentd");
        assert_eq!(serde_json::to_string(&s).unwrap(), "\"slack:#daffy/1712.33\"");
        assert_eq!(Source::new("a:b:c").detail(), Some("b:c"));
    }

    #[test]
    fn only_the_closed_families_are_item_sources() {
        for ok in ["cli", "slack:#daffy/1712.33", "agent:pm", "timer", "system", "tool:12"]
            .into_iter()
            .chain(["subsession:31", "subagent:lead", "parent"])
        {
            assert!(Source::new(ok).is_item(), "{ok}");
        }
        for bad in ["email:x", "agentd", "slack:", "", "Slack"] {
            assert!(!Source::new(bad).is_item(), "{bad}");
        }
        // An app's event lives in its own replica, not in an agent's inbox.
        assert!(!Source::new("app:shop").is_item());
    }
}
