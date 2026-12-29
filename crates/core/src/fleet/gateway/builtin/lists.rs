//! The two listing tools' input (`fleetd/fleet-tools.md`, "Tools"):
//! `fleet.alerts`'s `open`, `since`, `agent` and `limit`, and
//! `fleet.events`'s `agent`, `after`, `kinds` and `limit`. A `since` is RFC
//! 3339 or a duration back from fleetd's clock; a `limit` is at most
//! fleetd's `fleet_tools.max_rows`; a `kinds` entry is one of
//! [`READABLE_KINDS`]. Pure.

use std::time::Duration;

use crate::Timestamp;
use crate::units::parse_duration;

use super::{Call, Input, Since};

/// The alerts and the events `fleet.alerts` and `fleet.events` answer with
/// no `limit`.
const LIST_LIMIT: u64 = 50;

/// The `fleet_events` kinds `fleet.events` returns, and only these
/// (`fleetd/fleet-tools.md`, "Tools"): a `kinds` entry outside the list is
/// an error.
pub const READABLE_KINDS: [&str; 20] = [
    "fleetd_started",
    "kill_switch_set",
    "kill_switch_cleared",
    "fleet_budget_set",
    "agent_held",
    "agent_released",
    "agent_stopped",
    "agent_started",
    "command_queued",
    "command_applied",
    "alert",
    "alert_acked",
    "definition_saved",
    "restore_started",
    "replica_rebuilt",
    "tool_granted",
    "tool_revoked",
    "tool_backend_added",
    "tool_backend_removed",
    "tool_catalog_refreshed",
];

/// `fleet.alerts`: the open alerts with no argument, or those since a time.
pub(super) fn alerts_call(i: &Input<'_>, max_rows: u64) -> std::result::Result<Call, String> {
    let open = i.flag("open").unwrap_or(true);
    let since = match i.text("since") {
        Some(value) => since_of(&value)?,
        None => Since::Back(Duration::from_hours(24)),
    };
    let limit = limit_of(i.int("limit").unwrap_or(LIST_LIMIT), max_rows)?;
    Ok(Call::Alerts { open, since, agent: i.text("agent"), limit })
}

/// `fleet.events`: the readable rows after a seq.
pub(super) fn events_call(i: &Input<'_>, max_rows: u64) -> std::result::Result<Call, String> {
    let kinds = match i.texts("kinds") {
        Some(list) => {
            for kind in &list {
                if !READABLE_KINDS.contains(&kind.as_str()) {
                    return Err(format!(
                        "kind {kind} is not readable. Kinds: {}",
                        READABLE_KINDS.join(", ")
                    ));
                }
            }
            list
        }
        None => READABLE_KINDS.iter().map(|kind| (*kind).to_owned()).collect(),
    };
    let limit = limit_of(i.int("limit").unwrap_or(LIST_LIMIT), max_rows)?;
    Ok(Call::Events { agent: i.text("agent"), after: i.int("after").unwrap_or(0), kinds, limit })
}

/// A `since`: RFC 3339, or a duration back from fleetd's clock.
fn since_of(value: &str) -> std::result::Result<Since, String> {
    if let Ok(at) = value.parse::<jiff::Timestamp>() {
        return Ok(Since::At(Timestamp(at.as_millisecond())));
    }
    parse_duration(value)
        .map(Since::Back)
        .map_err(|_| format!("since {value} is not RFC 3339 or a duration such as 24h"))
}

/// A `limit` of a listing tool, at most `max_rows`.
fn limit_of(limit: u64, max_rows: u64) -> std::result::Result<u64, String> {
    if limit > max_rows {
        return Err(format!(
            "limit {limit} is over {max_rows}. \
             Page with after (fleet.events) or since (fleet.alerts)"
        ));
    }
    Ok(limit)
}
