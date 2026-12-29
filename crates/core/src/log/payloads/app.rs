//! App event payloads (`core/log.md`, "Event kinds"): one generic kind that
//! an external app writes into its own replica, so a new app's events never
//! need a new `daffy-core` release.
//!
//! It ships reader-first ("Schema rollout"): release N reads, upcasts and
//! indexes it; release N+1 writes it. Writing it is `NewEvent::new` with
//! `EventKind::AppEvent`; the log adds no rule of its own, because the app's
//! names and `data` are the app's to set.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Which daffy event or task caused an [`AppEvent`], and how far it is from
/// a person's ask (`core/log.md`, "App events").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppCausation {
    /// The seq of the daffy event or the task id that caused this event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// How many wakes from a person's ask (a person's ask is 0).
    #[serde(default)]
    pub depth: u8,
}

/// Event kind `app_event`: one event of an external app, in that app's
/// replica. The app names its own event types, and `data` holds its fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppEvent {
    /// The app, as its replica is named (`<app>.db`).
    pub app: String,
    /// The app's version at the event, for version-over-version reads.
    pub app_version: String,
    /// The app's name for what happened, for example `release.verified`.
    pub event_type: String,
    /// The app's thread: the events of one conversation, job or release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// Which daffy event or task caused this event, and its wake depth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub causation: Option<AppCausation>,
    /// The app's own fields. `log::fts` indexes its string leaves as text.
    pub data: Value,
}
