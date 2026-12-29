//! [`EventKind`]: every event kind with its typed payload, and the `(kind, v)`
//! upcast from any payload version this binary can read
//! (`core/log.md`, "Schema rollout", invariant 6).
//!
//! To change a payload: add the new type, bump its `v` in [`kinds!`], and add
//! an [`Upcast`] from the old `v` to [`UPCASTS`]. Old rows are never
//! rewritten; they are upcast on read. Ship the reader one release before the
//! writer ("Schema rollout").

use serde_json::Value;

use super::payloads::{
    AgentPaused, AgentResumed, AgentdStarted, AgentdStopping, AlertRaised, AppEvent, ArchiveAdded,
    CompactionCompleted, CompactionFailed, CompactionStarted, DefinitionLoaded, EventsPurged,
    FileChanged, GatewayCallCompleted, GatewayCallStarted, HookVerdict, InboxDelivered, InboxItem,
    StateChanged, StepCompleted, StepPoisoned, StepStarted, SubagentEnded, SubagentStarted,
    SubsessionSeeded, SubsessionStarted, TimerCancelled, TimerSet, WakeDecided,
};

/// The group of a kind that names none: [`KindGroup::Other`].
macro_rules! group {
    () => {
        KindGroup::Other
    };
    ($group:ident) => {
        KindGroup::$group
    };
}

macro_rules! kinds {
    ($($variant:ident($ty:ty) = $name:literal v $v:literal $(in $group:ident)?,)*) => {
        /// An event's kind and its typed payload, upcast to the current version.
        #[derive(Debug, Clone, PartialEq)]
        pub enum EventKind {
            $(
                #[doc = concat!("`", $name, "`")]
                $variant($ty),
            )*
        }

        impl EventKind {
            /// Every kind this binary writes, with its current `v`.
            pub const CURRENT: &[(&str, u32)] = &[$(($name, $v)),*];

            /// Every kind this binary writes, with its group.
            pub const GROUPED: &[(&str, KindGroup)] = &[$(($name, group!($($group)?))),*];

            /// The kind's name, the `kind` column.
            #[must_use]
            pub fn name(&self) -> &'static str {
                match self { $(Self::$variant(_) => $name),* }
            }

            /// The payload schema version this binary writes, the `v` column.
            #[must_use]
            pub fn version(&self) -> u32 {
                match self { $(Self::$variant(_) => $v),* }
            }

            /// The payload as JSON, the `payload` column.
            ///
            /// # Errors
            ///
            /// Only if a payload cannot be encoded, which the payload types rule out.
            pub fn to_payload(&self) -> serde_json::Result<String> {
                match self { $(Self::$variant(p) => serde_json::to_string(p)),* }
            }

            fn decode_current(name: &str, payload: Value) -> Option<serde_json::Result<Self>> {
                match name {
                    $($name => Some(serde_json::from_value(payload).map(Self::$variant)),)*
                    _ => None,
                }
            }
        }
    };
}

kinds! {
    AgentdStarted(AgentdStarted) = "agentd_started" v 1 in Lifecycle,
    AgentdStopping(AgentdStopping) = "agentd_stopping" v 1 in Lifecycle,
    DefinitionLoaded(DefinitionLoaded) = "definition_loaded" v 1 in Lifecycle,
    AgentPaused(AgentPaused) = "agent_paused" v 1 in Lifecycle,
    AgentResumed(AgentResumed) = "agent_resumed" v 1 in Lifecycle,
    AlertRaised(AlertRaised) = "alert_raised" v 1 in Lifecycle,
    StepStarted(StepStarted) = "step_started" v 1 in Steps,
    StepCompleted(StepCompleted) = "step_completed" v 1 in Steps,
    StepPoisoned(StepPoisoned) = "step_poisoned" v 1 in Steps,
    GatewayCallStarted(GatewayCallStarted) = "gateway_call_started" v 1 in Gateway,
    GatewayCallCompleted(GatewayCallCompleted) = "gateway_call_completed" v 1 in Gateway,
    HookVerdict(HookVerdict) = "hook_verdict" v 1 in Steps,
    InboxReceived(InboxItem) = "inbox_received" v 1 in Trigger,
    WakeDecided(WakeDecided) = "wake_decided" v 1 in Trigger,
    InboxDelivered(InboxDelivered) = "inbox_delivered" v 1 in Trigger,
    TimerSet(TimerSet) = "timer_set" v 1 in Trigger,
    TimerCancelled(TimerCancelled) = "timer_cancelled" v 1 in Trigger,
    CompactionStarted(CompactionStarted) = "compaction_started" v 1 in Context,
    CompactionCompleted(CompactionCompleted) = "compaction_completed" v 1 in Context,
    CompactionFailed(CompactionFailed) = "compaction_failed" v 1 in Context,
    StateChanged(StateChanged) = "state_changed" v 1 in Context,
    ArchiveAdded(ArchiveAdded) = "archive_added" v 1 in Context,
    FileChanged(FileChanged) = "file_changed" v 2 in Context,
    EventsPurged(EventsPurged) = "events_purged" v 1 in Lifecycle,
    SubsessionStarted(SubsessionStarted) = "subsession_started" v 1 in Children,
    SubsessionSeeded(SubsessionSeeded) = "subsession_seeded" v 1 in Children,
    SubagentStarted(SubagentStarted) = "subagent_started" v 1 in Children,
    SubagentEnded(SubagentEnded) = "subagent_ended" v 1 in Children,
    // An external app's own event, in that app's replica. This release only
    // reads it ("Schema rollout"): nothing here writes it yet.
    AppEvent(AppEvent) = "app_event" v 1 in App,
}

/// The group of an event kind, as the dashboard's log filter offers it
/// (`fleetd/dashboard.md`, "Agent log page"). A kind names its group in
/// [`kinds!`] (`in Steps`); one that names none is in [`Self::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KindGroup {
    Lifecycle,
    Steps,
    Gateway,
    Trigger,
    Context,
    Children,
    App,
    Other,
}

impl KindGroup {
    /// Every group, in the order a filter shows them.
    pub const ALL: [Self; 8] = [
        Self::Lifecycle,
        Self::Steps,
        Self::Gateway,
        Self::Trigger,
        Self::Context,
        Self::Children,
        Self::App,
        Self::Other,
    ];

    /// The group's name in a query (`?group=steps`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Lifecycle => "lifecycle",
            Self::Steps => "steps",
            Self::Gateway => "gateway",
            Self::Trigger => "trigger",
            Self::Context => "context",
            Self::Children => "children",
            Self::App => "app",
            Self::Other => "other",
        }
    }

    /// The group's title (`Steps`).
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Lifecycle => "Lifecycle",
            Self::Steps => "Steps",
            Self::Gateway => "Gateway",
            Self::Trigger => "Trigger",
            Self::Context => "Context",
            Self::Children => "Children",
            Self::App => "App",
            Self::Other => "Other",
        }
    }

    /// Every group's name, in [`Self::ALL`]'s order.
    pub fn names() -> impl Iterator<Item = &'static str> {
        Self::ALL.into_iter().map(Self::name)
    }

    /// The group named `name` (as [`Self::name`] gives it).
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|g| g.name() == name)
    }

    /// The group of the kind `kind`; a kind this binary does not write
    /// is in [`Self::Other`].
    #[must_use]
    pub fn of(kind: &str) -> Self {
        EventKind::GROUPED.iter().find(|(k, _)| *k == kind).map_or(Self::Other, |(_, g)| *g)
    }

    /// The kinds of the group, in [`EventKind::CURRENT`]'s order.
    pub fn kinds(self) -> impl Iterator<Item = &'static str> {
        EventKind::GROUPED.iter().filter(move |(_, g)| *g == self).map(|(k, _)| *k)
    }
}

/// Rewrites a payload of one version into the next.
pub type UpcastFn = fn(Value) -> Value;

/// One step of an upcast: a payload of `(kind, from)` to `(kind, from + 1)`.
#[derive(Debug, Clone, Copy)]
pub struct Upcast {
    pub kind: &'static str,
    pub from: u32,
    pub apply: UpcastFn,
}

/// Every upcast step this binary knows.
pub const UPCASTS: &[Upcast] = &[
    // file_changed v2: `old_hash` became optional (a file that was gone).
    // Every v1 payload has it, so a v1 payload is a valid v2 payload.
    Upcast { kind: "file_changed", from: 1, apply: |p| p },
];

/// Why a stored payload did not become an [`EventKind`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpcastError {
    /// This binary has no reader for `(kind, v)`: the log is newer than it.
    #[error("unknown event ({kind}, v{v})")]
    Unknown { kind: String, v: u32 },
    /// `(kind, v)` is known, but the payload does not match its schema.
    #[error("event ({kind}, v{v}) has a bad payload: {detail}")]
    Decode { kind: String, v: u32, detail: String },
}

/// The versions and upcasts that `upcast` reads with. A parameter so that a
/// test can check the upcast path before any kind has a `v` 2.
struct Schema<'a> {
    current: &'a [(&'a str, u32)],
    upcasts: &'a [Upcast],
}

const SCHEMA: Schema<'static> = Schema { current: EventKind::CURRENT, upcasts: UPCASTS };

impl Schema<'_> {
    fn chain(&self, kind: &str, v: u32) -> Option<Vec<UpcastFn>> {
        let current = self.current.iter().find(|(k, _)| *k == kind).map(|(_, v)| *v)?;
        if v == 0 || v > current {
            return None;
        }
        (v..current)
            .map(|from| {
                self.upcasts.iter().find(|u| u.kind == kind && u.from == from).map(|u| u.apply)
            })
            .collect()
    }

    fn upcast(&self, kind: &str, v: u32, payload: &str) -> Result<EventKind, UpcastError> {
        let steps =
            self.chain(kind, v).ok_or_else(|| UpcastError::Unknown { kind: kind.into(), v })?;
        let decode = |e: serde_json::Error| UpcastError::Decode {
            kind: kind.into(),
            v,
            detail: e.to_string(),
        };
        let value = serde_json::from_str(payload).map_err(decode)?;
        let value = steps.into_iter().fold(value, |p, f| f(p));
        match EventKind::decode_current(kind, value) {
            Some(r) => r.map_err(decode),
            None => Err(UpcastError::Unknown { kind: kind.into(), v }),
        }
    }
}

/// Whether this binary can read a payload of `(kind, v)`.
#[must_use]
pub fn can_read(kind: &str, v: u32) -> bool {
    SCHEMA.chain(kind, v).is_some()
}

/// Converts a stored payload of any readable version to the current type.
///
/// # Errors
///
/// [`UpcastError::Unknown`] when [`can_read`] is false;
/// [`UpcastError::Decode`] when the payload does not match its schema.
pub fn upcast(kind: &str, v: u32, payload: &str) -> Result<EventKind, UpcastError> {
    SCHEMA.upcast(kind, v, payload)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::log::payloads::PauseBy;

    fn rename_who_to_by(mut p: Value) -> Value {
        if let Some(who) = p.as_object_mut().and_then(|m| m.remove("who")) {
            p["by"] = who;
        }
        p
    }

    #[test]
    fn an_old_version_is_upcast_step_by_step_to_the_current_type() {
        // Pretend agent_resumed is at v 3, with upcasts 1 -> 2 -> 3.
        let schema = Schema {
            current: &[("agent_resumed", 3)],
            upcasts: &[
                Upcast { kind: "agent_resumed", from: 1, apply: rename_who_to_by },
                Upcast { kind: "agent_resumed", from: 2, apply: |p| p },
            ],
        };
        let want = EventKind::AgentResumed(AgentResumed { by: PauseBy::Fleetd });
        assert_eq!(schema.upcast("agent_resumed", 1, r#"{"who":"fleetd"}"#).unwrap(), want);
        assert_eq!(schema.upcast("agent_resumed", 3, r#"{"by":"fleetd"}"#).unwrap(), want);
        let too_new = schema.upcast("agent_resumed", 4, "{}").unwrap_err();
        assert_eq!(too_new, UpcastError::Unknown { kind: "agent_resumed".into(), v: 4 });
    }

    #[test]
    fn a_missing_upcast_step_makes_the_version_unreadable() {
        let schema = Schema { current: &[("agent_resumed", 2)], upcasts: &[] };
        assert!(schema.chain("agent_resumed", 1).is_none());
        assert!(schema.chain("agent_resumed", 2).is_some());
        // A kind in the version table that this binary has no type for.
        let ghost = Schema { current: &[("ghost", 1)], upcasts: &[] };
        assert!(matches!(ghost.upcast("ghost", 1, "{}"), Err(UpcastError::Unknown { .. })));
    }

    #[test]
    fn readable_versions_are_exactly_the_current_ones() {
        for (kind, v) in EventKind::CURRENT {
            assert!(can_read(kind, *v), "{kind}");
            assert!(!can_read(kind, v + 1), "{kind}");
            assert!(!can_read(kind, 0), "{kind}");
        }
        assert!(!can_read("no_such_kind", 1));
    }

    #[test]
    fn every_kind_has_one_group_and_the_named_groups_fit_a_filter_row() {
        assert_eq!(EventKind::GROUPED.len(), EventKind::CURRENT.len());
        let mut grouped: Vec<&str> =
            KindGroup::ALL.into_iter().flat_map(KindGroup::kinds).collect();
        let mut kinds: Vec<&str> = EventKind::CURRENT.iter().map(|(k, _)| *k).collect();
        grouped.sort_unstable();
        kinds.sort_unstable();
        assert_eq!(grouped, kinds);
        let used = KindGroup::ALL.into_iter().filter(|g| g.kinds().next().is_some()).count();
        assert!(used <= 8, "at most eight groups in a filter row: {used}");
        assert_eq!(KindGroup::of("step_completed"), KindGroup::Steps);
        assert_eq!(KindGroup::of("no_such_kind"), KindGroup::Other);
        for g in KindGroup::ALL {
            assert_eq!(KindGroup::parse(g.name()), Some(g));
        }
        assert_eq!(KindGroup::parse("Steps"), None);
    }

    #[test]
    fn the_group_names_are_all_of_them_in_order_and_parse_back() {
        let names: Vec<&str> = KindGroup::names().collect();
        assert_eq!(
            names,
            ["lifecycle", "steps", "gateway", "trigger", "context", "children", "app", "other"]
        );
        for (name, group) in names.into_iter().zip(KindGroup::ALL) {
            assert_eq!(KindGroup::parse(name), Some(group), "{name}");
        }
    }

    #[test]
    fn a_v1_file_changed_reads_as_v2() {
        let v1 = json!({"path": "/a", "old_hash": "size:1:mtime:2", "cause": "external"});
        let EventKind::FileChanged(f) = upcast("file_changed", 1, &v1.to_string()).unwrap() else {
            unreachable!("file_changed decodes as FileChanged")
        };
        assert_eq!(f.old_hash.map(|h| h.to_string()).as_deref(), Some("size:1:mtime:2"));
    }

    #[test]
    fn a_bad_payload_is_a_decode_error_naming_the_kind() {
        let err = upcast("agent_resumed", 1, r#"{"by":"nobody"}"#).unwrap_err();
        assert!(matches!(err, UpcastError::Decode { .. }));
        assert!(err.to_string().contains("(agent_resumed, v1)"), "{err}");
        assert!(matches!(upcast("agent_resumed", 1, "not json"), Err(UpcastError::Decode { .. })));
        let ok = upcast("agent_resumed", 1, &json!({"by": "operator"}).to_string()).unwrap();
        assert_eq!(ok, EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator }));
    }
}
