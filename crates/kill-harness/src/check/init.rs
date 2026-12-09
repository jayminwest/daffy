//! A data directory after a kill while a log was made: no `agent.db`, or
//! a whole one. For `agentd init` (`agentd/startup.md`, "Command line"), a
//! part of a log at `agent.db` is what a rerun of a subagent's spawn, or
//! startup, would take for a made agent. For `agentd subsession`
//! (`core/children.md`, "Lost"), it is a log with no task, which the
//! parent's item and fleetd's replica would name.

use std::path::Path;
use std::sync::Arc;

use agentd::startup::DB;
use daffy_core::Clock;
use daffy_core::log::{Event, EventKind, Store};

/// Ok when `root` has no `agent.db`, or one with its `agent` row, its
/// `definition_loaded` first and the `Init` compaction completed.
///
/// # Errors
///
/// What is missing from the `agent.db` that is there.
pub fn none_or_whole(root: &Path) -> Result<(), String> {
    none_or(root, None, |events| {
        let first = matches!(events.first().map(|e| &e.kind), Some(EventKind::DefinitionLoaded(_)));
        first && events.iter().any(|e| matches!(e.kind, EventKind::CompactionCompleted(_)))
    })
}

/// Ok when the subsession directory `dir` has no `agent.db`, or one with
/// its `agent` row naming `parent`, its `subsession_seeded` first and its
/// task (`children::subsession::open`).
///
/// # Errors
///
/// What is missing from the `agent.db` that is there.
pub fn sub_none_or_whole(dir: &Path, parent: &str) -> Result<(), String> {
    none_or(dir, Some(parent), |events| {
        let first = matches!(events.first().map(|e| &e.kind), Some(EventKind::SubsessionSeeded(_)));
        first && events.iter().any(|e| matches!(e.kind, EventKind::InboxReceived(_)))
    })
}

/// Ok when `dir` has no `agent.db`, or one whose `agent` row names
/// `parent` and whose events are `whole`.
fn none_or(dir: &Path, parent: Option<&str>, whole: fn(&[Event]) -> bool) -> Result<(), String> {
    let db = dir.join(DB);
    if !db.exists() {
        return Ok(());
    }
    let clock: Arc<dyn Clock> = Arc::new(daffy_core::SystemClock);
    let part = |e: &dyn std::fmt::Display| format!("it left an agent.db that is not whole: {e}");
    let store = Store::open(&db, clock).map_err(|e| part(&e))?;
    let agent = store.agent().map_err(|e| part(&e))?;
    if agent.parent.as_deref() != parent {
        return Err(part(&format!("its agent row names parent {:?}", agent.parent)));
    }
    let events = store.read(..).map_err(|e| part(&e))?;
    if whole(&events) {
        return Ok(());
    }
    let kinds: Vec<_> = events.iter().map(|e| e.kind.name()).collect();
    Err(part(&format!("its events are {kinds:?}")))
}
