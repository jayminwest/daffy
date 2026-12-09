//! Slack, the first remote channel (`fleetd/slack.md`,
//! `agentd/channels/slack.md`, P11, P12): the pure half of both sides.
//!
//! fleetd's side receives Slack's events for every agent's app:
//! [`verify_signature`] checks each request, [`route`] decides which agent a
//! `message` event addresses ("Addressed"), [`manifest`] and
//! [`authorize_url`] make and install each app, and [`tables`] holds the
//! `slack_*` tables with their reads and writes.
//!
//! agentd's side turns a queued event into an inbox item: [`item`] (source,
//! sender, dedupe key, meta), [`meta_schema`], and [`mentions`] for the names
//! the adapter looks up first.
//!
//! The inbound queue between the two is family-generic:
//! [`crate::fleet::inbound`].

mod item;
mod manifest;
pub(crate) mod route;
mod signature;
pub mod tables;

pub use item::{MAX_TEXT, item, mentions, meta_schema, sent_at};
pub use manifest::{BOT_EVENTS, BOT_SCOPES, authorize_url, events_url, manifest, redirect_url};
pub use route::{Addressed, Route, route};
pub use signature::{MAX_SKEW, sign, verify_signature};

/// The inbound queue's family of Slack items.
pub const FAMILY: &str = "slack";
