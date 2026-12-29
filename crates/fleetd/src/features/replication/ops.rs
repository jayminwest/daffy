//! The operator's ops (`daffy restore <agent>`, `daffy replica rebuild
//! <agent>`) and fleetd's watch: `replication_lag` and `replica_corrupt`,
//! over each agent's replica and each child's (M7).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::time::Duration;

use daffy_core::children::{ChildPath, Kind};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::definitions as defs;
use daffy_core::fleet::supervision::children::{self, Log};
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

/// The `agent` of a `restore` request.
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

/// The `agent` of a `replica_rebuild` request: an agent's name or a
/// child's path, whose replica is a file of its own (M7). The watch names
/// the child's path in `replica_corrupt`, so the rebuild takes one too.
fn replica_path(v: &Value) -> Result<ChildPath, ErrorBody> {
    let name = v.get("agent").and_then(Value::as_str).unwrap_or_default();
    ChildPath::parse(name).map_err(|e| {
        ErrorBody::new(
            "invalid",
            e.to_string(),
            Some("give the agent's name or a child's path: {\"agent\": \"pm/sub-3\"}".into()),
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
/// `agent` is an agent's name or a child's path (M7). The epoch of a
/// replica that cannot be read is the last `restore_started` (1 without
/// one).
fn rebuild(fleet: &Fleet, replicas: &Replicas, v: &Value) -> Result<Value, ErrorBody> {
    let agent = replica_path(v)?.to_string();
    let old = replicas.find(&agent).ok().flatten().and_then(|r| hold(&r).row().ok());
    let epoch = match &old {
        Some(row) => row.epoch,
        None => last_restore_epoch(fleet, &agent)?.unwrap_or(1),
    };
    let replicated_seq = old.map_or(Seq(0), |r| r.replicated_seq);
    let event = ReplicaRebuilt { epoch, replicated_seq };
    fleet
        .write(|db| db.append(&Actor::Operator, Some(agent.as_str()), &event))
        .map_err(|e| error_body(&e))?;
    replicas.close(&agent);
    let path = replicas.path(&agent);
    for suffix in ["", "-wal", "-shm"] {
        let mut p = path.clone().into_os_string();
        p.push(suffix);
        let _ = fs::remove_file(p);
    }
    let made = replicas.find_or_create(&agent, epoch).map_err(|e| log_body(&e))?;
    drop(made);
    Ok(json!({ "agent": agent, "epoch": epoch }))
}

fn last_restore_epoch(fleet: &Fleet, agent: &str) -> Result<Option<u64>, ErrorBody> {
    let payload: Option<String> = fleet
        .write(|db| {
            Ok(db
                .db()
                .query_row(
                    "SELECT payload FROM fleet_events WHERE kind = 'restore_started' AND agent = ?1
                     ORDER BY seq DESC LIMIT 1",
                    [agent],
                    |r| r.get(0),
                )
                .optional()?)
        })
        .map_err(|e| error_body(&e))?;
    Ok(payload.and_then(|p| serde_json::from_str::<RestoreStarted>(&p).ok()).map(|r| r.epoch))
}

/// The replica paths in an open episode of each watch alert. One that
/// recovered can alert again later.
#[derive(Clone, Default)]
struct Look {
    lagging: BTreeSet<String>,
    corrupt: BTreeSet<String>,
    /// Each path that fleetd knows lacks an event: since when.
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
/// text. `agent` is the replica's path: an agent's name or a child's.
type Raise = (String, &'static str, String);

/// One look. Returns the episodes open now, and an alert for each replica
/// path that newly passed its `replication.lag_alert` ([`lag_alert`])
/// since its last accepted request or in time lag ([`Behind`];
/// `replication_lag`), or whose file newly fails to open or read
/// (`replica_corrupt`). A path is an agent's, a child's (M7) or a
/// procedure run's call log, which the watch leaves alone ([`Seen::paths`]).
fn watch(fleet: &Fleet, replicas: &Replicas, was: &Look) -> (Look, Vec<Raise>) {
    let mut at = Watch {
        fleet,
        replicas,
        was,
        now: fleet.clock().now(),
        seen: Seen::default(),
        look: Look::default(),
        raises: Vec::new(),
    };
    let paths = at.seen.paths(fleet, replicas);
    for path in paths {
        at.one(&path);
    }
    (at.look, at.raises)
}

/// One look's state, so each step of it is a method: the replicas it reads,
/// the episodes open at the last look, and the ones it opens now.
struct Watch<'a> {
    fleet: &'a Fleet,
    replicas: &'a Replicas,
    was: &'a Look,
    now: Timestamp,
    seen: Seen,
    look: Look,
    raises: Vec<Raise>,
}

impl Watch<'_> {
    /// One replica path of this look.
    fn one(&mut self, path: &ChildPath) {
        let agent = path.to_string();
        match replica_row(self.replicas, &agent) {
            Row::Skip => {}
            Row::Corrupt(e) => self.corrupt(&agent, &e),
            Row::Read(row) => self.check_lag(path, &agent, &row),
        }
    }

    /// The `replica_corrupt` of a file that fails to open or read, once per
    /// episode: a rebuilt file ends it ([`Row`]).
    fn corrupt(&mut self, agent: &str, e: &LogError) {
        if !self.was.corrupt.contains(agent) {
            let text = replica::corrupt_text(agent, e);
            self.raises.push((agent.to_owned(), replica::CORRUPT_ALERT, text));
        }
        self.look.corrupt.insert(agent.to_owned());
    }

    /// The `replication_lag` of one replica, once per episode. An ended
    /// child pushes no more events, so no model call waits for its
    /// replica: its silence is no lag (`core/children.md`, "End").
    fn check_lag(&mut self, path: &ChildPath, agent: &str, row: &ReplicaRow) {
        let (fleet, replicas) = (self.fleet, self.replicas);
        let behind = Behind::after(self.was.behind.get(agent).copied(), row);
        if let Some(b) = behind {
            self.look.behind.insert(agent.to_owned(), b);
        }
        if self.seen.ended(replicas, path) {
            return;
        }
        let Some(alert) = lag(row, behind, self.now, lag_alert(fleet, path)) else { return };
        if !self.was.lagging.contains(agent) {
            self.raises.push((agent.to_owned(), alert.code.as_str(), alert.text));
        }
        self.look.lagging.insert(agent.to_owned());
    }
}

/// One replica at a look.
enum Row {
    Read(ReplicaRow),
    /// The file fails to open or read: `replica_corrupt`.
    Corrupt(LogError),
    /// No replica, or an error that is not corruption.
    Skip,
}

/// `path`'s replica at this look. A corrupt one is forgotten, so the next
/// look opens it again: a rebuilt file ends the episode.
fn replica_row(replicas: &Replicas, path: &str) -> Row {
    let row = match replicas.find(path) {
        Ok(Some(replica)) => hold(&replica).row(),
        Ok(None) => return Row::Skip,
        Err(e) => Err(e),
    };
    match row {
        Ok(row) => Row::Read(row),
        Err(e) if replica::is_corrupt(&e) => {
            replicas.close(path);
            Row::Corrupt(e)
        }
        Err(_) => Row::Skip,
    }
}

/// What a look reads besides the replicas themselves: which roots are
/// agents, and each parent replica's [`Log`] for the ended check.
#[derive(Default)]
struct Seen {
    roots: HashMap<String, bool>,
    parents: HashMap<String, Log>,
}

impl Seen {
    /// The replica paths of the logs of agents, at every depth: a child's
    /// (M7) or an agent's. A procedure run's VM pushes each agent call's
    /// log as a child of `run-<id>` (`fleetd/procedures.md`, "Data"), which
    /// is no agent, so the watch leaves those alone; a temporary restore
    /// file is no path.
    fn paths(&mut self, fleet: &Fleet, replicas: &Replicas) -> Vec<ChildPath> {
        replicas
            .agents()
            .into_iter()
            .filter_map(|p| ChildPath::parse(&p).ok())
            .filter(|p| self.is_agent(fleet, p.root()))
            .collect()
    }

    /// Whether `root` is an agent in fleetd's definitions, read once per
    /// look.
    fn is_agent(&mut self, fleet: &Fleet, root: &AgentName) -> bool {
        if let Some(&known) = self.roots.get(root.as_str()) {
            return known;
        }
        let known = fleet
            .reader()
            .ok()
            .and_then(|db| defs::is_agent(db.db(), root).ok())
            .unwrap_or(false);
        self.roots.insert(root.as_str().to_owned(), known);
        known
    }

    /// Whether child `path` has ended, as its parent's replica shows it: a
    /// subsession's `subsession:<step_id>` item, or a subagent's
    /// `subagent_ended` after its last start (`core/children.md`).
    fn ended(&mut self, replicas: &Replicas, path: &ChildPath) -> bool {
        let Some(parent) = path.parent() else { return false };
        let at = parent.to_string();
        let log = self
            .parents
            .entry(at.clone())
            .or_insert_with(|| children::read(&replicas.path(&at)).unwrap_or_default());
        match path.kind() {
            Kind::Subagent => path.subagent_name().is_some_and(|name| {
                log.subagents.iter().any(|s| s.name == name && s.ended_at.is_some())
            }),
            Kind::Subsession => path.step_id().is_some_and(|id| log.items.contains_key(&id)),
            Kind::Agent => false,
        }
    }
}

/// `path`'s `replication.lag_alert`, from its latest saved definition: a
/// subagent's own, a subsession's parent's (it runs on that definition), an
/// agent's.
fn lag_alert(fleet: &Fleet, path: &ChildPath) -> Duration {
    let owner = match path.kind() {
        Kind::Subagent => Some(path.clone()),
        Kind::Subsession => path.parent(),
        Kind::Agent => None,
    };
    let latest = || {
        let db = fleet.reader().ok()?;
        match &owner {
            Some(p) => defs::latest(db.db(), p).ok(),
            None => defs::latest(db.db(), path.root()).ok(),
        }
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
