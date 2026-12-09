//! The control socket protocol (`agentd/channels/cli.md`): the requests the
//! `daffy` client sends to agentd, the answers, the wire form of a log event
//! that `follow` streams, and the facts both sides read from the log.
//!
//! - [`Request`]: one NDJSON line, tagged by `op`.
//! - [`Answer`]: `{seq}`, and [`ErrorBody`]: `{error, code, hint}`.
//! - [`Status`]: the answer to `status`.
//! - [`WireEvent`]: `{seq, ts, kind, v, source, step_id, payload}`, and
//!   [`WireEvent::line`], its text line.
//! - [`paused`]: whether the agent is paused, from the log.
//! - [`apply_command`]: a `pause`, `resume` or `compact` command from fleetd;
//!   [`apply_parent`]: the cascade of a parent's pause to a subagent.
//! - [`purge()`]: the `purge` op, and its answer [`Purged`].
//! - [`Chat`]: turns followed events into `daffy chat` lines.
//!
//! IO stays out: agentd owns the server, `daffy` the client.

mod chat;
mod purge;

use std::ops::Bound;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::log::payloads::{AgentPaused, AgentResumed, PauseBy};
use crate::log::{Event, EventKind, LogError, NewEvent, Source, Store, UpcastError, upcast};
use crate::logline;
use crate::timefmt::Zone;
use crate::{Seq, Timestamp};

pub use chat::{Chat, Line};
pub use purge::{PurgeError, Purged, purge};

/// The socket file in the data directory.
pub const SOCKET: &str = "agentd.sock";

/// How long a client waits for an answer before it sends again.
pub const ANSWER_TIMEOUT_MS: u64 = 5_000;

/// How many times a client sends a request again before it gives up.
pub const RETRIES: u32 = 3;

/// One request line. The op names are the protocol; never rename one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// A message from the operator. `id` is the client's UUID, the dedupe key.
    Send { id: String, text: String },
    /// Pause the agent.
    Pause {
        #[serde(default)]
        reason: String,
    },
    /// Resume the agent.
    Resume {},
    /// The [`Status`].
    Status {},
    /// Stream events with `seq > since`. `kinds` filters by kind name. With
    /// `wait: false` the stream ends at the last event; else it waits for
    /// new commits.
    Follow {
        #[serde(default = "zero")]
        since: Seq,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kinds: Option<Vec<String>>,
        #[serde(default = "yes")]
        wait: bool,
    },
    /// Ask for a compaction; `emergency` runs one now on a paused agent.
    Compact {
        #[serde(default)]
        emergency: bool,
        #[serde(default)]
        reason: String,
    },
    /// Purge `match` from every event before the head. Both fields are
    /// required: a purge says what and why.
    Purge {
        #[serde(rename = "match")]
        needle: String,
        reason: String,
    },
    /// The parent link (`core/children.md`, "Parent link"): a `send` from
    /// the other agentd on the VM. `from` is a subagent's `<name>`, or the
    /// parent's path; `key` is the idempotency key of the `send` step.
    /// Answer: `{seq}` of the item.
    LinkSend { from: String, key: String, step_id: u64, text: String },
    /// Whether the item of `from`'s `send` with `key` is in the log:
    /// `{seq}`, or `{seq: null}`.
    LinkVerify { from: String, key: String },
    /// The cascade (`core/children.md`, "Cascade"): the parent paused
    /// (`paused`) or resumed. Answer: `{seq}`.
    LinkHold {
        paused: bool,
        #[serde(default)]
        reason: String,
    },
}

fn zero() -> Seq {
    Seq(0)
}

fn yes() -> bool {
    true
}

impl Request {
    /// The op name, for messages.
    #[must_use]
    pub fn op(&self) -> &'static str {
        match self {
            Self::Send { .. } => "send",
            Self::Pause { .. } => "pause",
            Self::Resume {} => "resume",
            Self::Status {} => "status",
            Self::Follow { .. } => "follow",
            Self::Compact { .. } => "compact",
            Self::Purge { .. } => "purge",
            Self::LinkSend { .. } => "link_send",
            Self::LinkVerify { .. } => "link_verify",
            Self::LinkHold { .. } => "link_hold",
        }
    }
}

/// The answer of `send`, `pause`, `resume` and `compact`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub seq: Seq,
}

/// An error answer. `code` is stable (the CLI contract's codes); `error` is
/// for people; `hint` says what to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl ErrorBody {
    #[must_use]
    pub fn new(code: &str, error: impl Into<String>, hint: Option<String>) -> Self {
        Self { error: error.into(), code: code.to_owned(), hint }
    }

    /// The error answer in `line`, if it is one.
    #[must_use]
    pub fn of(line: &Value) -> Option<Self> {
        line.get("error")?;
        serde_json::from_value(line.clone()).ok()
    }
}

/// `paused` in [`Status`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PausedView {
    pub by: PauseBy,
    pub reason: String,
    /// When, in the definition's time zone.
    pub since: String,
}

/// `step` in [`Status`]: the step in flight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepView {
    pub step_id: Seq,
    /// `model` or `tool`.
    pub kind: String,
    /// The tool name; null for a model step.
    pub tool: Option<String>,
    /// When it started, in the definition's time zone.
    pub started: String,
}

/// What the agent does now. `Paused` wins over every other activity: a
/// paused agent needs the operator (`agentd/channels/cli.md`, "Status").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    Idle,
    Step,
    Compacting,
    Paused,
}

/// The answer to `status` (`agentd/channels/cli.md`, "Status").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub agent: String,
    pub paused: Option<PausedView>,
    pub activity: Activity,
    pub step: Option<StepView>,
    /// The seq of the open `compaction_started`, or `None`.
    #[serde(default)]
    pub compaction: Option<Seq>,
    pub pending_items: u64,
    pub next_timer: Option<String>,
    pub head: Seq,
    /// The seq of the last event.
    pub last: Seq,
    pub context_tokens: u64,
    /// The version of the last `definition_loaded`.
    pub definition: Option<String>,
    pub binary: String,
    /// The definition's `timezone`; clients show times in it.
    pub timezone: String,
}

/// One event on the wire (`core/log.md`, "Wire encoding"): the payload at
/// the version this binary writes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireEvent {
    pub seq: Seq,
    pub ts: Timestamp,
    pub kind: String,
    pub v: u32,
    pub source: Source,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<Seq>,
    pub payload: Value,
}

impl WireEvent {
    /// The wire form of `e`.
    #[must_use]
    pub fn of(e: &Event) -> Self {
        let payload = e.kind.to_payload().ok().and_then(|p| serde_json::from_str(&p).ok());
        Self {
            seq: e.seq,
            ts: e.ts,
            kind: e.kind.name().to_owned(),
            v: e.kind.version(),
            source: e.source.clone(),
            step_id: e.step_id,
            payload: payload.unwrap_or(Value::Null),
        }
    }

    /// One line of `daffy log` and of the dashboard's agent log
    /// (`fleetd/dashboard.md`, "Log lines"): `<HH:MM:SS> <seq> <kind>
    /// <detail>` in aligned columns, the time in `zone` ([`logline`]).
    #[must_use]
    pub fn line(&self, zone: &Zone) -> String {
        logline::agent(self, zone).text()
    }

    /// The typed event, upcast to the current payload version.
    ///
    /// # Errors
    ///
    /// [`UpcastError`] when this binary cannot read the kind or payload.
    pub fn event(&self) -> Result<Event, UpcastError> {
        let kind = upcast(&self.kind, self.v, &self.payload.to_string())?;
        Ok(Event {
            seq: self.seq,
            ts: self.ts,
            kind,
            source: self.source.clone(),
            step_id: self.step_id,
        })
    }
}

/// The checks that `follow` runs on `kinds`: each is a kind this binary
/// writes.
///
/// # Errors
///
/// The first unknown name, and the valid ones.
pub fn check_kinds(kinds: &[String]) -> Result<(), ErrorBody> {
    let known: Vec<&str> = EventKind::CURRENT.iter().map(|(k, _)| *k).collect();
    match kinds.iter().find(|k| !known.contains(&k.as_str())) {
        None => Ok(()),
        Some(k) => Err(ErrorBody::new(
            "invalid",
            format!("unknown event kind {k:?}"),
            Some(format!("use one of: {}", known.join(", "))),
        )),
    }
}

/// A pause in effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paused {
    pub by: PauseBy,
    pub reason: String,
    pub since: Timestamp,
    /// The `agent_paused` event.
    pub seq: Seq,
}

/// Whether the agent is paused: the last `agent_paused` has no later
/// `agent_resumed` (`agentd/loop.md`, "Pause").
///
/// # Errors
///
/// Log failures.
pub fn paused(store: &Store) -> crate::log::Result<Option<Paused>> {
    let last: Option<i64> = store
        .db()
        .query_row(
            "SELECT MAX(seq) FROM events WHERE kind IN ('agent_paused', 'agent_resumed')",
            [],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(last) = last else { return Ok(None) };
    let seq = Seq(u64::try_from(last).map_err(|_| bad_seq(last))?);
    let event = store.read((Bound::Included(seq), Bound::Included(seq)))?.pop();
    Ok(match event {
        Some(Event { kind: EventKind::AgentPaused(p), ts, .. }) => {
            Some(Paused { by: p.by, reason: p.reason, since: ts, seq })
        }
        _ => None,
    })
}

/// Applies command `op` by `by` from fleetd (`fleetd/supervision.md`,
/// "Commands to agentd"; `fleetd/dashboard.md`, "Commands to agentd") and
/// returns the seq to ack: the event it appended, or the last seq when
/// none was needed. Each op sets a state, so applying one twice is safe;
/// an unknown op or `by` changes nothing.
///
/// - By `fleetd`: `pause` appends `agent_paused{by: Fleetd}` unless the
///   agent is paused. `resume` appends `agent_resumed{by: Fleetd}` only if
///   the last pause was by fleetd: a pause by the operator or by agentd is
///   the operator's (invariant 4).
/// - By `operator`, as `daffy pause` and `daffy resume`: `pause` appends
///   `agent_paused{by: Operator, reason}` unless the agent is paused.
///   `resume` appends `agent_resumed{by: Operator}` if it is paused.
/// - `compact` appends nothing here: the caller asks its loop for an
///   `Operator` compaction, as `daffy compact` does.
///
/// # Errors
///
/// Log failures.
pub fn apply_command(
    store: &mut Store,
    op: &str,
    by: &str,
    reason: &str,
) -> crate::log::Result<Seq> {
    use crate::fleet::supervision::{BY_FLEETD, BY_OPERATOR, PAUSE, RESUME};
    let who = match by {
        BY_FLEETD => PauseBy::Fleetd,
        BY_OPERATOR => PauseBy::Operator,
        _ => return store.last_seq(),
    };
    let paused = paused(store)?;
    let kind = match (op, paused) {
        (PAUSE, None) => EventKind::AgentPaused(AgentPaused { by: who, reason: reason.to_owned() }),
        (RESUME, Some(p)) if who == PauseBy::Operator || p.by == PauseBy::Fleetd => {
            EventKind::AgentResumed(AgentResumed { by: who })
        }
        _ => return store.last_seq(),
    };
    store.append(NewEvent::new(kind))
}

/// The cascade of a pause of the parent to a subagent (`core/children.md`,
/// "Cascade", A13), and the seq to answer: `paused` appends
/// `agent_paused{by: Parent, reason}` unless the subagent is paused; a
/// resume appends `agent_resumed{by: Parent}` only if the last pause was by
/// `Parent`, so a pause by any other cause stays. Each sets a state, so a
/// second call is safe.
///
/// # Errors
///
/// Log failures.
pub fn apply_parent(store: &mut Store, paused_now: bool, reason: &str) -> crate::log::Result<Seq> {
    let by = PauseBy::Parent;
    let kind = match (paused_now, paused(store)?) {
        (true, None) => EventKind::AgentPaused(AgentPaused { by, reason: reason.to_owned() }),
        (false, Some(p)) if p.by == by => EventKind::AgentResumed(AgentResumed { by }),
        _ => return store.last_seq(),
    };
    store.append(NewEvent::new(kind))
}

fn bad_seq(seq: i64) -> LogError {
    LogError::Corrupt { detail: format!("negative seq {seq}") }
}

#[cfg(test)]
mod tests;
