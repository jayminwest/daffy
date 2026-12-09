//! The checker. After each stop of agentd (a kill or the end of a run) it
//! opens the DB as agentd does, under agentd's lock, and asserts every
//! invariant of `core/log.md`, `core/step.md`, `core/compaction.md`,
//! `core/codemode.md` and `core/children.md` that the DB, the harness
//! files, the children's units and the fake fleetd can show. Each failure
//! is one line naming the invariant. [`Checker::subagent`] asserts the
//! same of the subagent's log (`core/children.md`, "Tests": the M1
//! invariants after a kill of its agentd), whenever its unit is stopped.

mod children;
mod codemode;
mod compaction;
pub mod init;
mod replica;
mod steps;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agentd::definition::Env;
use agentd::startup::open_checked;
use daffy_core::log::payloads::{OutputBody, StepOutput};
use daffy_core::log::{Event, EventKind, Store};
use daffy_core::timefmt::Zone;
use daffy_core::tools::ToolUser;
use daffy_core::{Clock, Hash, Seq};

use crate::fleet::{self, Fleet};
use crate::gateway::Gateway;
use crate::units::Units;

/// [`open_checked`] just after agentd stopped. A child that agentd forked
/// holds a copy of the lock's open file until it execs, also after agentd
/// died: a conflict is tried again, for at most 2 s. No other agentd runs
/// on the harness's directory, so a conflict that lasts is a real failure.
fn open_after_stop(
    root: &Path,
    clock: &Arc<dyn Clock>,
    env: &Env,
) -> Result<agentd::startup::Checked, agentd::exit::Exit> {
    let mut tries = 0;
    loop {
        match open_checked(root, clock, env) {
            Err(e) if e.code == agentd::exit::CONFLICT && tries < 400 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            other => return other,
        }
    }
}

/// What the checker remembers between stops: the log may only grow.
pub struct Checker {
    root: PathBuf,
    /// Where the test build's files are: the effects log, the script's
    /// state.
    files: PathBuf,
    /// `HOME` of the agent and its tools.
    home: PathBuf,
    /// A subagent's log: no children checks, and a run's end checks what
    /// a clean stop leaves only after one ([`clean_stop`]).
    subagent: bool,
    /// `(seq, hash of the whole row)` of every event at the last stop.
    rows: Vec<(i64, Hash)>,
    /// Every table and index at the last stop.
    schema: BTreeSet<String>,
    /// The fake fleetd's replica, in a run with replication on.
    replica: Option<fleet::Shared>,
    /// Its `replicated_seq` at the last stop.
    replicated: Seq,
    /// The fake fleetd's gateway, in a run with replication on.
    gateway: Option<Arc<Gateway>>,
    /// The fake fleetd's replicas of the children, and the requests it
    /// refused for naming no log of the agent.
    fleet_children: Option<(fleet::Children, Arc<std::sync::Mutex<Vec<String>>>)>,
    children: children::Children,
}

/// What a stop shows the harness.
pub struct Seen {
    /// The body of every `inbox_received`.
    pub items: Vec<String>,
    pub forks: compaction::Forks,
    /// `codemode` steps that completed `Ok` through the gateway.
    pub scripts: u32,
    /// Gateway calls that agentd sent again after a kill.
    pub resent: u32,
    pub children: children::Counts,
}

impl Checker {
    /// `fleet`: the run replicates to it, and each stop checks its replica.
    #[must_use]
    pub fn new(root: &Path, fleet: Option<&Fleet>) -> Self {
        Self {
            root: root.to_owned(),
            files: root.to_owned(),
            home: root.join("home"),
            subagent: false,
            rows: Vec::new(),
            schema: BTreeSet::new(),
            replica: fleet.map(|f| f.replica.clone()),
            replicated: Seq(0),
            gateway: fleet.map(|f| f.gateway.clone()),
            fleet_children: fleet.map(|f| (f.children.clone(), f.wrong.clone())),
            children: children::Children::default(),
        }
    }

    /// The checker of the subagent whose data directory is `dir`, whose
    /// unit's files are in `files`, with the agent's `home`.
    #[must_use]
    pub fn subagent(dir: &Path, files: &Path, home: &Path) -> Self {
        let c = Self::new(dir, None);
        Self { files: files.to_owned(), home: home.to_owned(), subagent: true, ..c }
    }

    /// The agent's environment: `HOME` is `<root>/home`.
    #[must_use]
    pub fn env(root: &Path) -> Env {
        Self::env_in(root, &root.join("home"))
    }

    /// The environment of the agent at `root`, with `home`.
    fn env_in(root: &Path, home: &Path) -> Env {
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata(root).map_or(0, |m| m.uid());
        Env {
            home: home.to_owned(),
            hook_owners: vec![0, uid],
            tool_user: ToolUser::Agentd,
            units: None,
            codemode: agentd::codemode::Launch::Thread,
        }
    }

    /// Checks the DB of a stopped agentd. `finished`: the run ended with a
    /// stop, so no step may be in flight and the files must match the log.
    ///
    /// # Errors
    ///
    /// One line per broken invariant, or the DB cannot be opened.
    pub fn check(&mut self, units: &Units, finished: bool) -> Result<Seen, Vec<String>> {
        let clock: Arc<dyn Clock> = Arc::new(daffy_core::SystemClock);
        let env = Self::env_in(&self.root, &self.home);
        let mut checked = open_after_stop(&self.root, &clock, &env)
            .map_err(|e| vec![format!("{}: {}; hint: {}", e.check, e.error, e.hint)])?;
        let mut errors = Vec::new();
        self.log(&mut checked.store, &mut errors).map_err(|e| vec![e])?;
        if let Some(shared) = &self.replica
            && let Some(r) = fleet::hold(shared).as_mut()
        {
            replica::check(&checked.store, r, &mut self.replicated, &mut errors);
        }
        let events = checked
            .store
            .read(..)
            .map_err(|e| vec![format!("log invariant 6: an event cannot be read: {e}")])?;
        blobs(&checked.store, &events, &mut errors).map_err(|e| vec![e])?;
        let finished = finished && (!self.subagent || clean_stop(&events));
        let files = steps::Files::read(&self.files).map_err(|e| vec![e])?;
        let zone =
            Zone::named(&checked.def.timezone).map_err(|e| vec![format!("timezone: {e}")])?;
        let s = steps::Steps::of(&events);
        s.check(&files, &mut errors);
        s.request(&checked.store, &checked.def, &zone, &mut errors);
        let forks = compaction::check(&events, &checked.def, &zone, &mut errors);
        let scripts = codemode::check(&events, self.gateway.as_deref(), &mut errors);
        let cx = children::Ctx {
            root: &self.root,
            units,
            def: &checked.def,
            replicas: self.fleet_children.as_ref().map(|(c, _)| c),
            wrong: self.fleet_children.as_ref().map(|(_, w)| &**w),
        };
        let children = if self.subagent {
            children::Counts::default()
        } else {
            self.children.check(&cx, &events, finished, &mut errors)
        };
        if finished {
            // A compaction may stay open: a stop takes effect at the
            // boundary between two fork steps, and the next start resumes it.
            s.finished(&self.home, &mut errors);
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let items = events
            .into_iter()
            .filter_map(|e| match e.kind {
                EventKind::InboxReceived(i) => Some(i.body),
                _ => None,
            })
            .collect();
        let resent = self.gateway.as_ref().map_or(0, |g| g.resent());
        Ok(Seen { items, forks, scripts, resent, children })
    }

    /// Log invariants 1, 2, 4, 7, 9 and 12: rows never change, `seq` only
    /// grows, `step_id <= seq`, the schema only grows, projections equal a
    /// rebuild.
    fn log(&mut self, store: &mut Store, errors: &mut Vec<String>) -> Result<(), String> {
        let db = store.db();
        let rows = query(db, ROWS, |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, String>(2)?))
        })?;
        let mut last = 0;
        for (seq, step_id, _) in &rows {
            if *seq <= last {
                errors.push(format!("log invariant 2: seq {seq} follows seq {last}"));
            }
            if step_id.is_some_and(|s| s > *seq) {
                errors.push(format!("log invariant 4: event {seq} has step_id {step_id:?}"));
            }
            last = *seq;
        }
        let rows: Vec<(i64, Hash)> =
            rows.into_iter().map(|(seq, _, row)| (seq, Hash::of(row.as_bytes()))).collect();
        match self.rows.iter().zip(&rows).find(|(old, new)| old != new) {
            Some(((seq, _), _)) => errors.push(format!(
                "log invariant 1: event {seq} changed or was deleted since the last stop"
            )),
            None if rows.len() < self.rows.len() => errors.push(format!(
                "log invariant 1: the log had {} events and has {}",
                self.rows.len(),
                rows.len()
            )),
            None => {}
        }
        self.rows = rows;
        let schema: BTreeSet<String> = query(
            db,
            "SELECT type || ' ' || name FROM sqlite_master WHERE name NOT LIKE 'sqlite_%'",
            |r| r.get(0),
        )?
        .into_iter()
        .collect();
        if let Some(gone) = self.schema.difference(&schema).next() {
            errors.push(format!("log invariant 7: {gone} was in the schema and is gone"));
        }
        self.schema = schema;
        match store.projections_match_rebuild() {
            Ok(true) => {}
            Ok(false) => errors.push("log invariant 9: a projection differs from a rebuild".into()),
            Err(e) => return Err(format!("log invariant 9: cannot rebuild: {e}")),
        }
        Ok(())
    }
}

/// Whether the last life of agentd on `events` ended with a clean stop:
/// its `agentd_stopping` follows the last `agentd_started`. A kill that no
/// restart follows (one while a stop runs) leaves steps in flight for good.
fn clean_stop(events: &[Event]) -> bool {
    let life = events.iter().rev().find_map(|e| match e.kind {
        EventKind::AgentdStarted(_) => Some(false),
        EventKind::AgentdStopping(_) => Some(true),
        _ => None,
    });
    life.unwrap_or(false)
}

/// `(seq, step_id, the whole row as text)` of every event, in seq order.
const ROWS: &str = "SELECT seq, step_id, ts || '|' || kind || '|' || v || '|' || source || '|' || \
                    COALESCE(step_id, '') || '|' || payload FROM events ORDER BY seq";

/// Log invariant 10: every blob's hash is the sha256 of its bytes, and every
/// blob an event at or after the head refers to exists (`gc_blobs(new_head)`
/// deletes the others; no purge runs yet).
fn blobs(store: &Store, events: &[Event], errors: &mut Vec<String>) -> Result<(), String> {
    let stored = query(store.db(), "SELECT hash, bytes FROM blobs", |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
    })?;
    for (hash, bytes) in &stored {
        if Hash::of(bytes).as_str() != hash {
            errors.push(format!("log invariant 10: blob {hash} does not hash to its name"));
        }
    }
    let names: BTreeSet<&str> = stored.iter().map(|(h, _)| h.as_str()).collect();
    let head = store.head().map_err(|e| format!("cannot read the head: {e}"))?;
    for e in events.iter().filter(|e| e.seq >= head) {
        if let EventKind::StepCompleted(c) = &e.kind
            && let StepOutput::Tool(out) = &c.output
            && let OutputBody::Blob { blob, .. } | OutputBody::Image { image: blob, .. } = &out.body
            && !names.contains(blob.as_str())
        {
            errors.push(format!("log invariant 10: event {} refers to missing blob {blob}", e.seq));
        }
    }
    Ok(())
}

fn query<T>(
    db: &rusqlite::Connection,
    sql: &str,
    f: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, String> {
    let mut stmt = db.prepare(sql).map_err(|e| format!("cannot read the DB: {e}"))?;
    let rows = stmt.query_map([], f).map_err(|e| format!("cannot read the DB: {e}"))?;
    rows.collect::<rusqlite::Result<_>>().map_err(|e| format!("cannot read the DB: {e}"))
}

#[cfg(test)]
mod tests {
    use daffy_core::log::payloads::{AgentdStarted, AgentdStopping, StopCause};
    use daffy_core::log::{Event, EventKind, Source};
    use daffy_core::{Seq, Timestamp};

    use super::clean_stop;

    /// `lives` in order: `true` an `agentd_stopping`, `false` an
    /// `agentd_started`.
    fn log(lives: &[bool]) -> Vec<Event> {
        let started = || AgentdStarted {
            binary: "agentd".into(),
            definition: "v1".into(),
            down_ms: 0,
            in_flight: 0,
            poisoned: 0,
        };
        let kind = |stop: bool| {
            if stop {
                EventKind::AgentdStopping(AgentdStopping { reason: StopCause::Operator })
            } else {
                EventKind::AgentdStarted(started())
            }
        };
        (1..)
            .zip(lives)
            .map(|(seq, stop)| Event {
                seq: Seq(seq),
                ts: Timestamp(0),
                kind: kind(*stop),
                source: Source::agentd(),
                step_id: None,
            })
            .collect()
    }

    #[test]
    fn only_a_stop_after_the_last_start_is_clean() {
        assert!(clean_stop(&log(&[false, true])));
        assert!(clean_stop(&log(&[false, true, false, true])));
        // Killed in its last life, or never started.
        assert!(!clean_stop(&log(&[false])));
        assert!(!clean_stop(&log(&[false, true, false])));
        assert!(!clean_stop(&log(&[])));
    }
}
