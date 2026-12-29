//! The operator's ops (`daffy restore <agent>`, `daffy replica rebuild
//! <agent>`) and fleetd's watch: `replication_lag` and `replica_corrupt`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::time::Duration;

use daffy_core::control::ErrorBody;
use daffy_core::fleet::definitions as defs;
use daffy_core::fleet::{Actor, AgentName};
use daffy_core::log::LogError;
use daffy_core::log::payloads::AlertRaised;
use daffy_core::replica::{self, AcceptError, ReplicaRebuilt, ReplicaRow, RestoreStarted};
use daffy_core::{Seq, Timestamp};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

use super::{Replicas, hold};
use crate::features::supervision;
use crate::fleet::error_body;
use crate::{Fleet, Parts, blocking};

/// fleetd raises `replication_lag` for an agent it has not heard from, or
/// that lags in time, for its `replication.lag_alert`; this default when its latest saved
/// definition does not parse.
const LAG_ALERT: Duration = Duration::from_secs(120);
/// How often the lag watch looks.
const LAG_EVERY: Duration = Duration::from_secs(1);

pub(super) fn parts(parts: Parts, fleet: &Fleet, replicas: &Replicas) -> Parts {
    let (f1, r1) = (fleet.clone(), replicas.clone());
    let (f2, r2) = (fleet.clone(), replicas.clone());
    let (f3, r3) = (fleet.clone(), replicas.clone());
    parts
        .op("restore", move |v| {
            let (fleet, replicas) = (f1.clone(), r1.clone());
            async move { blocking(move || restore(&fleet, &replicas, &v)).await }
        })
        .op("replica_rebuild", move |v| {
            let (fleet, replicas) = (f2.clone(), r2.clone());
            async move { blocking(move || rebuild(&fleet, &replicas, &v)).await }
        })
        .task(async move {
            let mut look = Look::default();
            loop {
                tokio::time::sleep(LAG_EVERY).await;
                let (fleet, replicas, was) = (f3.clone(), r3.clone(), look.clone());
                let found = tokio::task::spawn_blocking(move || watch(&fleet, &replicas, &was));
                let Ok((now, raises)) = found.await else { continue };
                for (agent, code, text) in raises {
                    supervision::raise(&f3, &agent, code, text).await;
                }
                look = now;
            }
        })
}

/// The `agent` of an op request.
fn agent(v: &Value) -> Result<AgentName, ErrorBody> {
    let name = v.get("agent").and_then(Value::as_str).unwrap_or_default();
    AgentName::parse(name).map_err(|e| {
        ErrorBody::new(
            "invalid",
            e.to_string(),
            Some("give the agent's name: {\"agent\": \"pm\"}".into()),
        )
    })
}

fn log_body(e: &LogError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint().map(str::to_owned))
}

fn no_replica(agent: &AgentName) -> ErrorBody {
    ErrorBody::new(
        "not_found",
        format!("fleetd has no replica of {agent}"),
        Some("the agent's VM must reach fleetd once (the fleetd integration)".into()),
    )
}

/// Step 1 of a restore: `restore_started`, then the new epoch.
fn restore(fleet: &Fleet, replicas: &Replicas, v: &Value) -> Result<Value, ErrorBody> {
    let agent = agent(v)?;
    let replica = replicas.find(agent.as_str()).map_err(|e| log_body(&e))?;
    let replica = replica.ok_or_else(|| no_replica(&agent))?;
    let mut replica = hold(&replica);
    let row = replica.row().map_err(|e| log_body(&e))?;
    let event = RestoreStarted { epoch: row.epoch + 1, replicated_seq: row.replicated_seq };
    fleet
        .write(|db| db.append(&Actor::Operator, Some(agent.as_str()), &event))
        .map_err(|e| error_body(&e))?;
    let done = replica.restore().map_err(|e| match e {
        AcceptError::Log(e) => log_body(&e),
        other => ErrorBody::new("invalid", other.to_string(), None),
    })?;
    Ok(json!({
        "agent": agent,
        "epoch": done.epoch,
        "replicated_seq": done.replicated_seq,
        "ts": done.ts,
    }))
}

/// `daffy replica rebuild <agent>`: an empty replica with the same epoch.
/// The epoch of a replica that cannot be read is the last
/// `restore_started` (1 without one).
fn rebuild(fleet: &Fleet, replicas: &Replicas, v: &Value) -> Result<Value, ErrorBody> {
    let agent = agent(v)?;
    let old = replicas.find(agent.as_str()).ok().flatten().and_then(|r| hold(&r).row().ok());
    let epoch = match &old {
        Some(row) => row.epoch,
        None => last_restore_epoch(fleet, &agent)?.unwrap_or(1),
    };
    let replicated_seq = old.map_or(Seq(0), |r| r.replicated_seq);
    let event = ReplicaRebuilt { epoch, replicated_seq };
    fleet
        .write(|db| db.append(&Actor::Operator, Some(agent.as_str()), &event))
        .map_err(|e| error_body(&e))?;
    replicas.close(agent.as_str());
    let path = replicas.path(agent.as_str());
    for suffix in ["", "-wal", "-shm"] {
        let mut p = path.clone().into_os_string();
        p.push(suffix);
        let _ = fs::remove_file(p);
    }
    let made = replicas.find_or_create(agent.as_str(), epoch).map_err(|e| log_body(&e))?;
    drop(made);
    Ok(json!({ "agent": agent, "epoch": epoch }))
}

fn last_restore_epoch(fleet: &Fleet, agent: &AgentName) -> Result<Option<u64>, ErrorBody> {
    let payload: Option<String> = fleet
        .write(|db| {
            Ok(db
                .db()
                .query_row(
                    "SELECT payload FROM fleet_events WHERE kind = 'restore_started' AND agent = ?1
                     ORDER BY seq DESC LIMIT 1",
                    [agent.as_str()],
                    |r| r.get(0),
                )
                .optional()?)
        })
        .map_err(|e| error_body(&e))?;
    Ok(payload.and_then(|p| serde_json::from_str::<RestoreStarted>(&p).ok()).map(|r| r.epoch))
}

/// The agents in an open episode of each watch alert. One that recovered
/// can alert again later.
#[derive(Clone, Default)]
struct Look {
    lagging: BTreeSet<String>,
    corrupt: BTreeSet<String>,
    /// Each agent that fleetd knows lacks an event: since when.
    behind: BTreeMap<String, Behind>,
}

/// fleetd's lower bound on an agent's time lag (`agentd/replication.md`,
/// "Lag"): the push at `since` reported `agent_seq` `upto`, past fleetd's
/// row, so the first event fleetd lacks existed then. That holds while
/// `replicated_seq` is below `upto`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Behind {
    upto: Seq,
    since: Timestamp,
}

impl Behind {
    /// The bound after a look at `row`, given the one before; `None` when
    /// fleetd has every event the agent reported.
    pub(super) fn after(was: Option<Self>, row: &ReplicaRow) -> Option<Self> {
        if row.replicated_seq >= row.agent_seq {
            return None;
        }
        match was {
            Some(b) if row.replicated_seq < b.upto => Some(b),
            _ => Some(Self { upto: row.agent_seq, since: row.last_contact }),
        }
    }
}

/// An alert the watch raises through [`supervision::raise`]: agent, code,
/// text.
type Raise = (String, &'static str, String);

/// One look. Returns the episodes open now, and an alert for each agent
/// that newly passed its `replication.lag_alert` ([`lag_alert`]) since its
/// last accepted request or in time lag ([`Behind`]; `replication_lag`), or
/// whose replica newly fails
/// to open or read (`replica_corrupt`).
fn watch(fleet: &Fleet, replicas: &Replicas, was: &Look) -> (Look, Vec<Raise>) {
    let now = fleet.clock().now();
    let (mut look, mut raises) = (Look::default(), Vec::new());
    for agent in replicas.agents() {
        let row = match replicas.find(&agent) {
            Ok(Some(replica)) => hold(&replica).row(),
            Ok(None) => continue,
            Err(e) => Err(e),
        };
        let row = match row {
            Ok(row) => row,
            Err(e) if replica::is_corrupt(&e) => {
                // Opened again next look: a rebuilt file ends the episode.
                replicas.close(&agent);
                if !was.corrupt.contains(&agent) {
                    let text = replica::corrupt_text(&agent, &e);
                    raises.push((agent.clone(), replica::CORRUPT_ALERT, text));
                }
                look.corrupt.insert(agent);
                continue;
            }
            Err(_) => continue,
        };
        let behind = Behind::after(was.behind.get(&agent).copied(), &row);
        if let Some(b) = behind {
            look.behind.insert(agent.clone(), b);
        }
        let limit = lag_alert(fleet, &agent);
        let Some(alert) = lag(&row, behind, now, limit) else { continue };
        if !was.lagging.contains(&agent) {
            raises.push((agent.clone(), alert.code.as_str(), alert.text));
        }
        look.lagging.insert(agent);
    }
    (look, raises)
}

/// `agent`'s `replication.lag_alert`, from its latest saved definition.
fn lag_alert(fleet: &Fleet, agent: &str) -> Duration {
    let latest = || {
        let name = AgentName::parse(agent).ok()?;
        let db = fleet.reader().ok()?;
        defs::latest(db.db(), &name).ok()
    };
    latest()
        .and_then(|v| daffy_core::definition::parse(&v.text).ok())
        .map_or(LAG_ALERT, |d| d.replication.lag_alert)
}

/// `replication_lag` when `now - last_contact` or the time lag (at least
/// `now - behind.since`) passes `limit`. With 0 events queued the text says
/// no contact with fleetd, not that model calls wait (daffy-269ecd).
pub(super) fn lag(
    row: &ReplicaRow,
    behind: Option<Behind>,
    now: Timestamp,
    limit: Duration,
) -> Option<AlertRaised> {
    let since = behind.map_or(row.last_contact, |b| b.since.min(row.last_contact));
    let behind = now.saturating_since(since);
    if behind <= limit {
        return None;
    }
    let events = row.agent_seq.get().saturating_sub(row.replicated_seq.get());
    Some(AlertRaised::replication_lag(events, behind))
}
