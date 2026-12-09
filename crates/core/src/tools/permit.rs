//! Permit: what the model can call, from `tools.enabled` at call time.

use std::collections::BTreeMap;

use crate::Timestamp;
use crate::children::{Kind, permit_child};

/// The tools a compaction fork may call. Every other tool is not available
/// during compaction.
pub const FORK_TOOLS: [&str; 4] = ["read", "write", "edit", "search"];

/// `tools.enabled` of the definition at call time, with the time each tool
/// that an earlier definition enabled was disabled.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Enabled {
    names: Vec<String>,
    disabled_at: BTreeMap<String, Timestamp>,
}

impl Enabled {
    /// `names` enabled, with no history: a tool not in `names` was never enabled.
    #[must_use]
    pub fn new<S: Into<String>>(names: impl IntoIterator<Item = S>) -> Self {
        let mut names: Vec<String> = names.into_iter().map(Into::into).collect();
        names.sort();
        names.dedup();
        Self { names, disabled_at: BTreeMap::new() }
    }

    /// The enabled set after a sequence of `definition_loaded` events, each
    /// given as its `ts` and its `tools.enabled`, oldest first. A tool that
    /// one load has and the next does not was disabled at the `ts` of the
    /// next load; the latest removal wins.
    #[must_use]
    pub fn from_history<S: AsRef<str>>(loads: &[(Timestamp, Vec<S>)]) -> Self {
        let mut current = Self::default();
        for (ts, names) in loads {
            let next = Self::new(names.iter().map(AsRef::as_ref));
            let mut disabled_at = std::mem::take(&mut current.disabled_at);
            for gone in current.names.iter().filter(|n| !next.contains(n)) {
                disabled_at.insert(gone.clone(), *ts);
            }
            disabled_at.retain(|n, _| !next.contains(n));
            current = Self { names: next.names, disabled_at };
        }
        current
    }

    /// The enabled names, sorted.
    #[must_use]
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Whether `name` is enabled.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.names.binary_search_by(|n| n.as_str().cmp(name)).is_ok()
    }

    /// When `name` was disabled, if an earlier definition enabled it.
    #[must_use]
    pub fn disabled_at(&self, name: &str) -> Option<Timestamp> {
        self.disabled_at.get(name).copied()
    }
}

/// The permit check over the tools array `array` (sorted names) in a log of
/// `kind`. The error is the `Revoked` text. `render_time` gives a time as
/// the model sees it (`core/context.md`, "Time format").
pub(super) fn permit(
    array: &[&str],
    name: &str,
    fork: bool,
    kind: Kind,
    enabled: &Enabled,
    render_time: &dyn Fn(Timestamp) -> String,
) -> Result<(), String> {
    if fork && !FORK_TOOLS.contains(&name) {
        return Err(format!(
            "tool {name} is not available during compaction. Use: {}.",
            FORK_TOOLS.join(", ")
        ));
    }
    permit_child(kind, name)?;
    if !array.contains(&name) {
        return Err(format!("tool {name} does not exist. Tools: {}.", array.join(", ")));
    }
    if fork || enabled.contains(name) {
        return Ok(());
    }
    let list = enabled.names().join(", ");
    match enabled.disabled_at(name) {
        Some(ts) => {
            Err(format!("tool {name} was disabled at {}. Enabled: {list}.", render_time(ts)))
        }
        None => Err(format!("tool {name} is not enabled. Enabled: {list}.")),
    }
}
