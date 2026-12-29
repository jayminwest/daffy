//! The reads of the Fleet page and the agent page (`fleetd/dashboard.md`,
//! "Sources"): each value from its one source. Status, VM, seqs, lag,
//! versions and 24 h usage are supervision's view (as `daffy fleet
//! status`); the rest is the replica, `fleet.db` and the latest definition.
//! No writes.

use daffy_core::control::ErrorBody;
use daffy_core::fleet::dashboard::{self, AgentHead};
use daffy_core::fleet::dashboard_channel as channel;
use daffy_core::fleet::supervision::acks::{self, Open};
use daffy_core::fleet::supervision::poisoned::PoisonedStep;
use daffy_core::fleet::supervision::{self as sup, status};
use daffy_core::fleet::{AgentName, FleetDb};
use daffy_core::log::Event;
use daffy_core::proxy::calls;
use daffy_core::proxy::provider_down::{self, Outage};
use daffy_core::replica::read::{self, LogFilter};
use daffy_core::units::Usd;
use daffy_core::{Seq, Timestamp, replica};

use crate::Fleet;
use crate::features::supervision::{self, View};
use crate::fleet::error_body;

/// One row of the agents table.
pub(super) struct AgentRow {
    pub view: View,
    /// The kind and time of the replica's last event.
    pub last: Option<(String, Timestamp)>,
    /// Pending inbox items.
    pub inbox: u64,
    /// The latest definition's `limits.daily_cost`.
    pub daily_cost: Option<Usd>,
    /// The agent's open alerts, oldest first.
    pub alerts: Vec<Open>,
}

impl AgentRow {
    pub fn name(&self) -> &str {
        &self.view.agent
    }
}

/// The Fleet page.
pub(super) struct FleetView {
    pub kill_switch: bool,
    pub budget: Option<Usd>,
    /// Every open alert, of the agents and the fleet, oldest first.
    pub alerts: Vec<Open>,
    /// The open upstream outages (`provider_down`), oldest first: the first
    /// is the page's first tile.
    pub outages: Vec<Outage>,
    /// In the status order, then by name: agents that need the operator first.
    pub agents: Vec<AgentRow>,
}

/// The Overview's values but its cells and its log lines.
pub(super) struct AgentView {
    pub row: AgentRow,
    /// The heading and sub-menu of the agent's pages.
    pub head: AgentHead,
    /// The replica's pause projection: Resume, not Pause and Compact now.
    pub paused: bool,
    /// Each poisoned step with its `poisoned` alert's replica seq.
    pub poisoned: Vec<PoisonedStep>,
    /// The running definition enables the `dashboard` channel.
    pub dashboard: bool,
}

pub(super) fn replica_body(agent: &str, e: &daffy_core::log::LogError) -> ErrorBody {
    ErrorBody::new(
        "replica",
        format!("cannot read the replica of {agent}: {e}"),
        Some(format!("run daffy replica rebuild {agent} on the fleet VM if it stays")),
    )
}

/// `agent`'s row, from `db` (a reader).
pub(super) fn agent_row(
    fleet: &Fleet,
    db: &FleetDb,
    agent: &AgentName,
) -> Result<AgentRow, ErrorBody> {
    let name = agent.as_str();
    let path = replica::file(fleet.data(), name);
    let view = supervision::view(fleet, db, agent);
    let last = read::last(&path).map_err(|e| replica_body(name, &e))?;
    let inbox = daffy_core::fleet::dashboard::inbox_pending(&path)
        .map_err(|e| replica_body(name, &e.into()))?;
    let alerts = acks::open(db.db(), Some(name)).map_err(|e| error_body(&e))?;
    let daily_cost = calls::daily_cost(db.db(), name);
    Ok(AgentRow { view, last, inbox, daily_cost, alerts })
}

/// The Fleet page's values.
pub(super) fn fleet_view(fleet: &Fleet, db: &FleetDb) -> Result<FleetView, ErrorBody> {
    let names = sup::agents(db.db()).map_err(|e| error_body(&e))?;
    let mut agents = Vec::with_capacity(names.len());
    for name in names.iter().filter_map(|n| AgentName::parse(n).ok()) {
        agents.push(agent_row(fleet, db, &name)?);
    }
    agents.sort_by(|a, b| (a.view.status.rank(), a.name()).cmp(&(b.view.status.rank(), b.name())));
    Ok(FleetView {
        kill_switch: sup::kill_switch(db.db()).map_err(|e| error_body(&e))?,
        budget: calls::fleet_budget(db.db()).map_err(|e| error_body(&e.into()))?,
        alerts: acks::open(db.db(), None).map_err(|e| error_body(&e))?,
        outages: provider_down::outages(db.db()).map_err(|e| error_body(&e.into()))?,
        agents,
    })
}

/// The Overview's values but its cells and its log lines.
pub(super) fn agent_view(
    fleet: &Fleet,
    db: &FleetDb,
    agent: &AgentName,
) -> Result<AgentView, ErrorBody> {
    let row = agent_row(fleet, db, agent)?;
    let path = replica::file(fleet.data(), agent.as_str());
    let sqlite = |e: rusqlite::Error| replica_body(agent.as_str(), &e.into());
    let paused = status::replica_view(&path).map_err(sqlite)?.paused;
    let poisoned = sup::poisoned::alerts(&path).map_err(sqlite)?;
    let head = agent_head(fleet, agent)?;
    let dashboard = channel::enabled(&path).map_err(|e| replica_body(agent.as_str(), &e))?;
    Ok(AgentView { row, head, paused, poisoned, dashboard })
}

/// `agent`'s status, for the title line of its pages.
pub(super) fn agent_status(fleet: &Fleet, db: &FleetDb, agent: &AgentName) -> status::Status {
    supervision::view(fleet, db, agent).status
}

/// The title line and tabs of `agent`'s pages, from its replica.
pub(super) fn agent_head(fleet: &Fleet, agent: &AgentName) -> Result<AgentHead, ErrorBody> {
    dashboard::agent_head(fleet.data(), agent).map_err(|e| replica_body(agent.as_str(), &e))
}

/// One page of `agent`'s log, newest first.
pub(super) fn log_page(
    fleet: &Fleet,
    agent: &AgentName,
    filter: &LogFilter,
    before: Option<Seq>,
) -> Result<Vec<Event>, ErrorBody> {
    let path = replica::file(fleet.data(), agent.as_str());
    let limit = fleet.settings().page_events;
    read::log_page(&path, filter, before, limit).map_err(|e| replica_body(agent.as_str(), &e))
}
