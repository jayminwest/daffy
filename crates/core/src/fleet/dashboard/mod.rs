//! The dashboard's reads (`fleetd/dashboard.md`). Each value comes from
//! its one source ("Sources"); the dashboard keeps no copy.
//!
//! The reads that every page shares, the counts in the menu (`Inbox (n)`
//! and `Alerts (n)`) and the head of an agent's pages:
//!
//! - [`inbox_pending`]: one agent's pending inbox items, from its replica
//!   (the `inbox` projection of `core/inbox.md`), read-only.
//! - [`open_alerts`]: the `alert` rows not acknowledged.
//! - [`counts`]: both, over every agent in `agents`.
//! - [`agent_head`]: the heading and sub-menu of an agent's pages: the
//!   running definition's role, version and `state.md`, the agent's
//!   pending items and its running children.
//!
//! The reads of the primitive pages (M9, "Primitive pages", V5): pure
//! functions of the replica and `fleet.db` handles they get and the `now`
//! they get, one set for an agent and a child ([`Subject`]):
//!
//! - [`primitive_of`] and [`fields`]: the definition field -> primitive
//!   map and each page's "Definition fields" rows.
//! - [`effective()`]: the running definition, or a subsession's narrowed one.
//! - [`context_view`] (and [`tail`]), [`model_view`], [`trigger_view`],
//!   [`tools_view`], [`harness_view`]: the data of each page's parts.
//! - [`overview()`]: the Overview's cells, from the five views, so the
//!   Overview and the pages cannot disagree.
//!
//! The chart reads ([`charts`]): per-UTC-day and per-step series over a
//! page's `?days=` range, read by a chart and its table alike.

pub mod charts;
mod context;
mod effective;
mod fields;
#[cfg(test)]
mod fixture;
mod harness;
mod model;
mod overview;
mod subject;
mod tools;
mod trigger;

use std::path::Path;

use rusqlite::{Connection, OpenFlags};

use super::{AgentName, FleetError, Result, supervision};
use crate::context::ContextError;
use crate::log::LogError;
use crate::{definition, files, replica};

pub use context::{
    ContextView, HeadInfo, NextChange, Part, StateInfo, TailBlock, context_view, tail,
};
pub use effective::{Base, Effective, Narrowed, effective};
pub use fields::{FieldRow, fields, primitive_of};
pub use harness::{HarnessView, HookRow, Pause, VerdictAt, harness_view};
pub use model::{Budget, Call, ModelView, PathUsage, model_view};
pub use overview::{
    ContextCell, HarnessCell, ModelCell, Overview, ToolsCell, TriggerCell, Views, overview,
};
pub use subject::{Primitive, Subject};
pub use tools::{InFlight, Job, ToolStep, ToolsView, tools_view};
pub use trigger::{ChannelRow, TriggerView, Woke, trigger_view};

/// A primitive page's read that failed: the replica, its context or
/// `fleet.db`.
#[derive(Debug, thiserror::Error)]
pub enum ViewError {
    #[error(transparent)]
    Log(#[from] LogError),
    #[error(transparent)]
    Context(#[from] ContextError),
    #[error(transparent)]
    Fleet(#[from] FleetError),
}

impl ViewError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Log(e) => e.code(),
            Self::Context(e) => e.code(),
            Self::Fleet(e) => e.code(),
        }
    }
}

impl From<rusqlite::Error> for ViewError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Log(e.into())
    }
}

/// A read-only connection to the replica at `path`: the replication
/// feature is its one writer. `None` without a file.
fn read_only(path: &Path) -> std::result::Result<Option<Connection>, LogError> {
    if !path.exists() {
        return Ok(None);
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Ok(Some(Connection::open_with_flags(path, flags)?))
}

/// A count from SQLite, never negative.
fn count(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

/// The counts of the menu.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Pending inbox items of every agent.
    pub inbox: u64,
    /// Open alerts of every agent and the fleet.
    pub alerts: u64,
}

/// The items of the replica at `path` that wait for the agent (`pending`
/// or `deferred`). An agent with no replica yet has none.
///
/// # Errors
///
/// SQLite failures on a replica file that exists.
pub fn inbox_pending(path: &Path) -> rusqlite::Result<u64> {
    if !path.exists() {
        return Ok(0);
    }
    // Read-only: the replication feature is the replica's one writer.
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)?;
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM inbox WHERE status IN ('pending', 'deferred')",
        [],
        |r| r.get(0),
    )?;
    Ok(u64::try_from(n).unwrap_or(0))
}

/// The open alerts: `alert` rows of every agent and the fleet with no
/// ack ([`supervision::acks::open`]).
///
/// # Errors
///
/// SQLite failures; an alert payload that does not decode.
pub fn open_alerts(db: &Connection) -> Result<u64> {
    Ok(u64::try_from(supervision::acks::open(db, None)?.len()).unwrap_or(u64::MAX))
}

/// The menu's counts: `fleet.db` is `db`, fleetd's data directory `data`
/// (for the replicas).
///
/// # Errors
///
/// SQLite failures of `fleet.db` or of a replica.
pub fn counts(db: &Connection, data: &Path) -> Result<Counts> {
    let mut inbox = 0;
    for agent in supervision::agents(db)? {
        inbox += inbox_pending(&replica::file(data, &agent))?;
    }
    Ok(Counts { inbox, alerts: open_alerts(db)? })
}

/// What the heading of an agent's pages shows, from its replica.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentHead {
    /// The running definition's `role`; empty without one.
    pub role: String,
    /// The running definition's version.
    pub running: Option<u64>,
    /// The path of its `state.md` ([`files::state_path`]).
    pub state: Option<String>,
    /// The pending inbox items ([`inbox_pending`]).
    pub inbox: u64,
    /// The running children at every depth ([`supervision::children::running`]).
    pub children: u64,
}

/// The [`AgentHead`] of `agent`, from its replica under fleetd's data
/// directory `data` and those of its children. The running definition is
/// the last `definition_loaded` ([`replica::running_text`]); an agent with
/// no replica or none loaded has no role, version or `state.md`.
///
/// # Errors
///
/// SQLite failures on a replica file that exists.
pub fn agent_head(data: &Path, agent: &AgentName) -> std::result::Result<AgentHead, LogError> {
    let path = replica::file(data, agent.as_str());
    let text = replica::running_text(&path)?;
    let running = text.as_deref().and_then(definition::number);
    let def = text.as_deref().and_then(|t| definition::parse(t).ok());
    Ok(AgentHead {
        role: def.as_ref().map(|d| d.role.clone()).unwrap_or_default(),
        running,
        state: def.as_ref().map(files::state_path),
        inbox: inbox_pending(&path)?,
        children: supervision::children::running(data, agent)?,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::fleet::definitions::{self, SCHEMA};
    use crate::fleet::supervision::{self, acks, alerts};
    use crate::fleet::{Actor, AgentName, BASE, DB, FleetDb};
    use crate::log::payloads::{DefinitionLoaded, InboxItem, SubagentStarted};
    use crate::log::{EventKind, NewEvent, Source, Store};
    use crate::{Clock, FakeClock, Timestamp};

    fn item(key: &str) -> NewEvent {
        NewEvent::new(EventKind::InboxReceived(InboxItem {
            source: Source::new("cli"),
            sender: None,
            sent_at: Timestamp(0),
            dedupe_key: key.into(),
            body: key.into(),
            meta: json!({}),
            ambient: false,
        }))
    }

    const PM: &str = "name = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n";

    #[test]
    fn the_counts_are_each_agents_pending_items_and_the_open_alerts_and_an_ack_closes_one() {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
        let mut db = FleetDb::open(&dir.path().join(DB), clock.clone()).unwrap();
        db.migrate(&[BASE, SCHEMA, supervision::SCHEMA]).unwrap();
        assert_eq!(counts(db.db(), dir.path()).unwrap(), Counts::default());
        for name in ["ops", "pm"] {
            let text = PM.replace("\"pm\"", &format!("\"{name}\""));
            definitions::add(&mut db, AgentName::parse(name).unwrap(), &text, "t", "").unwrap();
        }
        // `ops` has no replica yet; `pm` has two items waiting.
        std::fs::create_dir(dir.path().join(replica::DIR)).unwrap();
        let mut log = Store::create(&replica::file(dir.path(), "pm"), "pm", clock).unwrap();
        log.append(item("a")).unwrap();
        log.append(item("b")).unwrap();
        let down = alerts::raise(&mut db, Some("pm"), "agent_down", "down").unwrap();
        alerts::raise(&mut db, None, "disk_low", "full").unwrap();
        assert_eq!(counts(db.db(), dir.path()).unwrap(), Counts { inbox: 2, alerts: 2 });
        acks::ack(&mut db, &[down], &Actor::Operator, "seen").unwrap();
        assert_eq!(counts(db.db(), dir.path()).unwrap(), Counts { inbox: 2, alerts: 1 });
    }
    #[test]
    fn the_agent_head_is_the_running_definitions_role_version_and_state_and_the_pending_items() {
        use crate::replica::{After, Replica, batch};
        let dir = tempfile::tempdir().unwrap();
        let path = replica::file(dir.path(), "pm");
        let pm = AgentName::parse("pm").unwrap();
        assert_eq!(agent_head(dir.path(), &pm).unwrap(), AgentHead::default());
        std::fs::create_dir(dir.path().join(replica::DIR)).unwrap();
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
        let mut log = Store::create(&dir.path().join("pm.agent.db"), "pm", clock.clone()).unwrap();
        // The replica of all of `log`, anew.
        let replicate = |log: &Store| {
            let _ = std::fs::remove_file(&path);
            let mut r = Replica::create(&path, 1, clock.clone()).unwrap();
            r.accept("pm", &batch(log, &After::start(), 1 << 20).unwrap()).unwrap();
        };
        log.append(item("a")).unwrap();
        replicate(&log);
        let head = agent_head(dir.path(), &pm).unwrap();
        assert_eq!(head, AgentHead { inbox: 1, ..AgentHead::default() });
        let text = format!(
            "version = 3\n{PM}role = \"project manager\"\ntools.workdir = \"/w\"\n\
             state.path = \"notes/state.md\"\n"
        );
        let loaded = DefinitionLoaded { version: "v3".into(), text };
        log.append(NewEvent::new(EventKind::DefinitionLoaded(loaded))).unwrap();
        let started = SubagentStarted { name: "lead".into(), definition: "1".into() };
        log.append(NewEvent::new(EventKind::SubagentStarted(started))).unwrap();
        replicate(&log);
        let head = agent_head(dir.path(), &pm).unwrap();
        assert_eq!(
            head,
            AgentHead {
                role: "project manager".into(),
                running: Some(3),
                state: Some("/w/notes/state.md".into()),
                inbox: 1,
                children: 1,
            }
        );
    }
}
