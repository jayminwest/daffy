//! The subsession watcher (`core/children.md`, "Result item", "Lost",
//! "Log after the end", "Cascade"): a thread that polls every
//! [`POLL`](crate::agent::POLL), like the background job watcher
//! ([`crate::agent::jobs`]). Each poll gives each subsession whose unit is
//! gone its one `subsession:<step_id>` item (`done`, `failed`, `ended` or
//! `lost`) through the shared inbox handle, and freezes (paused) or thaws
//! each one that runs. It pauses each subagent that runs (by `Parent`) or
//! resumes it, as the agent is paused or not (A13), over the parent link.
//! Every [`CLEAN_EVERY`] polls it removes the data directory of each
//! subsession whose item is in the log, and of each ended subagent, once
//! fleetd has every event of its log: it pushes the tail the child's own
//! task left behind. Startup step 11 starts the unit of
//! each subagent that has none, then runs one poll.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use daffy_core::Clock;
use daffy_core::channels::InboxHandle as _;
use daffy_core::children::{Outcome, result_item, subagent};
use daffy_core::log::{LogError, Store};
use daffy_core::{Seq, Timestamp};
use tokio::runtime::Handle;

use super::{Started, Subsessions, completed, items, log_of, path_of, started};
use crate::agent::{Shared, lock};
use crate::channels::link;
use crate::replication::Link;
use crate::startup::DB;

/// The polls between two looks for data directories to remove.
pub const CLEAN_EVERY: u32 = 30;

/// What one poll found.
#[derive(Debug, Default)]
pub struct Polled {
    /// Each subsession whose unit is gone, with how it ended.
    pub ended: Vec<(Seq, Outcome)>,
    /// One line per failed call, each said once until it changes.
    pub errors: Vec<String>,
}

/// The watcher's state.
#[derive(Debug)]
pub struct Watch {
    subs: Subsessions,
    /// `true`: frozen. A subsession not in it has an unknown hold, so the
    /// next poll sets it.
    held: BTreeMap<Seq, bool>,
    /// The last error line of each subsession.
    reported: BTreeMap<Seq, String>,
    /// `true`: paused by the cascade. As `held`, for each subagent.
    paused: BTreeMap<String, bool>,
    /// The last error line of each subagent.
    told: BTreeMap<String, String>,
}

impl Watch {
    #[must_use]
    pub fn new(subs: Subsessions) -> Self {
        let (held, reported) = (BTreeMap::new(), BTreeMap::new());
        Self { subs, held, reported, paused: BTreeMap::new(), told: BTreeMap::new() }
    }

    /// One look at each subsession of `store` with no item. A spawn step
    /// still in flight is skipped: its unit may not run yet.
    ///
    /// # Errors
    ///
    /// Log failures. A failed unit call is a line in [`Polled::errors`].
    pub fn poll(&mut self, store: &Mutex<Store>, now: Timestamp) -> Result<Polled, LogError> {
        let (pending, pause, agent, subagents) = {
            let store = lock(store);
            let items = items(&store)?;
            let mut pending = Vec::new();
            for (id, s) in started(&store)? {
                if !items.contains_key(&id) && completed(&store, id)? {
                    pending.push(s);
                }
            }
            let pause = daffy_core::control::paused(&store)?;
            (pending, pause, store.agent()?.name, subagent::running(store.db())?)
        };
        let paused = pause.is_some();
        let mut polled = Polled::default();
        let reason = pause.map(|p| format!("parent {agent} paused: {}", p.reason));
        self.cascade(&subagents, reason.as_deref(), &mut polled.errors);
        self.held.retain(|id, _| pending.iter().any(|s| s.event.step_id == *id));
        self.reported.retain(|id, _| pending.iter().any(|s| s.event.step_id == *id));
        for s in &pending {
            match self.look(s, paused, now) {
                Ok(Some(outcome)) => polled.ended.push((s.event.step_id, outcome)),
                Ok(None) => {
                    self.reported.remove(&s.event.step_id);
                }
                Err(line) if self.reported.get(&s.event.step_id) == Some(&line) => {}
                Err(line) => {
                    polled.errors.push(line.clone());
                    self.reported.insert(s.event.step_id, line);
                }
            }
        }
        Ok(polled)
    }

    /// Pauses (`reason`: the agent is paused) or resumes each subagent in
    /// `running` whose last cascade differs. Only one that took is kept.
    fn cascade(&mut self, running: &[String], reason: Option<&str>, errors: &mut Vec<String>) {
        self.paused.retain(|n, _| running.contains(n));
        self.told.retain(|n, _| running.contains(n));
        let paused = reason.is_some();
        for name in running {
            if self.paused.get(name) == Some(&paused) {
                continue;
            }
            self.paused.remove(name);
            let socket = link::child_socket(&self.subs.data, name);
            match link::hold(&socket, paused, reason.unwrap_or_default()) {
                Ok(()) => {
                    self.paused.insert(name.clone(), paused);
                    self.told.remove(name);
                }
                Err(e) => {
                    let what = if paused { "pause" } else { "resume" };
                    let line = format!("agentd: cannot {what} subagent {name}: {e}");
                    if self.told.get(name) != Some(&line) {
                        errors.push(line.clone());
                        self.told.insert(name.clone(), line);
                    }
                }
            }
        }
    }

    /// The outcome of `s` if its unit is gone, else its hold set.
    fn look(
        &mut self,
        s: &Started,
        paused: bool,
        now: Timestamp,
    ) -> Result<Option<Outcome>, String> {
        let (id, unit) = (s.event.step_id, &s.event.unit);
        let runs = self
            .subs
            .runs(unit)
            .map_err(|e| format!("agentd: cannot check subsession unit {unit}: {e}"))?;
        if !runs {
            self.held.remove(&id);
            return self.subs.outcome(s, now).map(Some);
        }
        if self.held.get(&id) == Some(&paused) {
            return Ok(None);
        }
        // Only a hold that took is kept: a failed one is tried again.
        self.held.remove(&id);
        let what = if paused { "freeze" } else { "thaw" };
        self.subs
            .hold(unit, paused)
            .map_err(|e| format!("agentd: cannot {what} subsession unit {unit}: {e}"))?;
        self.held.insert(id, paused);
        Ok(None)
    }

    /// Removes the data directory of each subsession whose item is in
    /// `store` and whose unit is gone, once fleetd has every event of its
    /// log (`replicated_seq` = its last seq), after it pushes the tail
    /// fleetd lacks. A directory with no log goes at once. With no fleetd, every directory with a log stays,
    /// and so does one whose log is there but does not open. A failure
    /// is a line; the next clean tries again. Each directory goes in one
    /// rename ([`remove`]); a clean first removes what a kill left of one
    /// ([`sweep`]).
    pub fn clean(&self, store: &Mutex<Store>, fleetd: Option<(&Link, &Handle)>) -> Vec<String> {
        let mut errors = Vec::new();
        sweep(&self.subs.data, &mut errors);
        let (items, parent) = {
            let store = lock(store);
            (items(&store), store.agent().map(|a| a.name))
        };
        let (Ok(items), Ok(parent)) = (items, parent) else { return errors };
        let ids = self.subs.with_dirs().unwrap_or_else(|e| {
            errors.push(format!("agentd: cannot list the subsession directories: {e}"));
            Vec::new()
        });
        for id in ids {
            let dir = self.subs.dir(id);
            if !items.contains_key(&id) {
                continue;
            }
            let log = match open(&dir) {
                Ok(log) => log,
                Err(kept) => {
                    errors.push(kept);
                    continue;
                }
            };
            if let Some(log) = log {
                let Some(fleetd) = fleetd else { continue };
                let Ok(path) = path_of(&parent, id) else { continue };
                if let Err(line) = drain(fleetd, &path.to_string(), &log) {
                    errors.push(line);
                    continue;
                }
            }
            if let Err(e) = remove(&dir) {
                errors.push(format!("agentd: cannot remove {}: {e}", dir.display()));
            }
        }
        self.clean_subagents(store, fleetd, &mut errors);
        errors
    }

    /// [`Watch::clean`] of each ended subagent's directory (A24): its unit
    /// is gone, it has no subsession directory left, and fleetd has every
    /// event of its log, its tail pushed as for a subsession. With no fleetd, every directory stays.
    fn clean_subagents(
        &self,
        store: &Mutex<Store>,
        fleetd: Option<(&Link, &Handle)>,
        errors: &mut Vec<String>,
    ) {
        let Some((link, rt)) = fleetd else { return };
        let (all, parent) = {
            let store = lock(store);
            (subagent::subagents(store.db()), store.agent().map(|a| a.name))
        };
        let (Ok(all), Ok(parent)) = (all, parent) else { return };
        for s in all.iter().filter(|s| s.ended.is_some()) {
            let dir = self.subs.child_dir(&s.name);
            match self.subs.child_done(&s.name) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    errors.push(format!("agentd: cannot check subagent {}: {e}", s.name));
                    continue;
                }
            }
            let log = match open(&dir) {
                Ok(log) => log,
                Err(kept) => {
                    errors.push(kept);
                    continue;
                }
            };
            let path = format!("{parent}/{}", s.name);
            if let Some(log) = log
                && let Err(line) = drain((link, rt), &path, &log)
            {
                errors.push(line);
                continue;
            }
            if let Err(e) = remove(&dir) {
                errors.push(format!("agentd: cannot remove {}: {e}", dir.display()));
            }
        }
    }
}

/// The prefix of the name a data directory takes while [`remove`] removes
/// it: `.gone-<name>`, beside it. No step id and no subagent's name starts
/// with a dot, so no child's directory has such a name.
pub(crate) const GONE: &str = ".gone-";

/// Removes the data directory `dir` in one step (daffy-68ccc9): renames it
/// to [`GONE`]`<name>`, then removes that. `remove_dir_all` on `dir` itself
/// takes its files one by one, so a kill of agentd in it (a failpoint of
/// another thread, or the exit after SIGTERM) left a part of `dir`: its
/// `agent.db` gone and the rest there, or its `agent.db` without its WAL.
/// Now a kill leaves `dir` whole, or gone and the renamed part, which
/// [`sweep`] removes at the next clean. A directory that another removal
/// took first (gone, or its renamed part gone) is removed: no error.
///
/// # Errors
///
/// The rename or the removal fails.
pub(crate) fn remove(dir: &Path) -> std::io::Result<()> {
    let Some(name) = dir.file_name() else { return std::fs::remove_dir_all(dir) };
    let to = dir.with_file_name(format!("{GONE}{}", name.to_string_lossy()));
    // What a kill left of an earlier removal of the same name.
    if let Err(e) = std::fs::remove_dir_all(&to)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e);
    }
    let gone = |r: std::io::Result<()>| match r {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    };
    gone(std::fs::rename(dir, &to).and_then(|()| std::fs::remove_dir_all(&to)))
}

/// Removes each [`GONE`] directory in `<data>/sub/` and `<data>/children/`:
/// what a kill left of a [`remove`]. A failure is a line.
fn sweep(data: &Path, errors: &mut Vec<String>) {
    let parents = ["sub", "children"].map(|p| data.join(p));
    let lists = parents.iter().filter_map(|p| std::fs::read_dir(p).ok());
    for entry in lists.flatten().flatten() {
        if !entry.file_name().to_string_lossy().starts_with(GONE) {
            continue;
        }
        let path = entry.path();
        if let Err(e) = std::fs::remove_dir_all(&path) {
            errors.push(format!("agentd: cannot remove {}: {e}", path.display()));
        }
    }
}

/// The child's log in `dir`; `None` only when it has none. A log that is
/// there but does not open is the error line: its directory stays
/// (`agentd/replication.md`, "A child's data directory").
fn open(dir: &Path) -> Result<Option<Store>, String> {
    log_of(dir).map_err(|e| {
        format!(
            "agentd: cannot read the log in {}: {e} ({}). The directory stays.\nhint: fix or \
             restore its {DB}; agentd removes the directory once the log opens and fleetd has \
             every event",
            dir.display(),
            e.code(),
        )
    })
}

/// Pushes the tail of child `path`'s `log` that fleetd lacks: its own
/// replication task is gone (daffy-a882). `Ok`: fleetd has every event.
fn drain((link, rt): (&Link, &Handle), path: &str, log: &Store) -> Result<(), String> {
    rt.block_on(link.drain(path, log))
        .map_err(|e| format!("agentd: cannot push the log of {path} to fleetd: {e}"))
}

/// One poll: every ended subsession's item into the inbox. Failures are
/// lines on agentd's stderr; the next poll tries again.
pub(crate) fn poll(shared: &Shared, watch: &mut Watch, clock: &dyn Clock) {
    let polled = match watch.poll(&shared.store, clock.now()) {
        Ok(polled) => polled,
        Err(e) => {
            (shared.stderr)(&format!("agentd: cannot read the subsessions: {e}"));
            return;
        }
    };
    for line in &polled.errors {
        (shared.stderr)(line);
    }
    if polled.ended.is_empty() {
        return;
    }
    let def = shared.current().def;
    for (id, outcome) in polled.ended {
        let item = result_item(id, &outcome, &def);
        let source = item.source.clone();
        if let Err(e) = shared.receive(item) {
            (shared.stderr)(&format!("agentd: cannot receive the result of {source}: {e}"));
        }
    }
}

/// What the watcher thread needs besides the agent.
pub(crate) struct Thread {
    pub clock: Arc<dyn Clock>,
    pub every: Duration,
    /// fleetd's replica state, for [`Watch::clean`].
    pub fleetd: Option<(Link, Handle)>,
}

/// Polls every `t.every` until the agent is dropped or stops; cleans at
/// the first poll and every [`CLEAN_EVERY`] after it.
pub(crate) fn spawn(shared: &Arc<Shared>, mut watch: Watch, t: Thread) {
    let shared: Weak<Shared> = Arc::downgrade(shared);
    std::thread::spawn(move || {
        let mut polls: u32 = 0;
        loop {
            std::thread::sleep(t.every);
            let Some(shared) = shared.upgrade() else { return };
            if shared.stopping() {
                return;
            }
            poll(&shared, &mut watch, t.clock.as_ref());
            if polls.is_multiple_of(CLEAN_EVERY) {
                let fleetd = t.fleetd.as_ref().map(|(l, h)| (l, h));
                for line in watch.clean(&shared.store, fleetd) {
                    (shared.stderr)(&line);
                }
            }
            polls = polls.wrapping_add(1);
        }
    });
}

/// Starts the unit of each subagent that runs in the log and has none
/// (`agentd/vm.md`, `daffy-child@.service`): a start after a kill, or a
/// spawn whose start step ended before its unit started, brings it back.
fn restart(subs: &Subsessions, shared: &Shared) {
    let running = subagent::running(lock(&shared.store).db());
    let running = match running {
        Ok(r) => r,
        Err(e) => {
            (shared.stderr)(&format!("agentd: cannot read the subagents: {e}"));
            return;
        }
    };
    for name in running {
        let started = match subs.subagent_runs(&name) {
            Ok(true) => Ok(()),
            Ok(false) => subs.start_subagent(&name),
            Err(e) => Err(e),
        };
        if let Err(e) = started {
            let unit = subagent::unit(&name);
            (shared.stderr)(&format!("agentd: cannot start subagent unit {unit}: {e}"));
        }
    }
}

/// Startup step 11, after the background jobs: the item of each
/// subsession that ended while agentd was down, then the watcher thread,
/// every `every` (none without: a test polls). Nothing without units.
pub(crate) fn start(
    subs: Option<&Subsessions>,
    shared: &Arc<Shared>,
    clock: &Arc<dyn Clock>,
    (runtime, every): (&Handle, Option<Duration>),
) {
    let Some(subs) = subs else { return };
    restart(subs, shared);
    let mut watch = Watch::new(subs.clone());
    poll(shared, &mut watch, clock.as_ref());
    let Some(every) = every else { return };
    let fleetd = subs
        .fleetd()
        .map(|url| (Link::new(url).with_signer(subs.signer().cloned()), runtime.clone()));
    spawn(shared, watch, Thread { clock: clock.clone(), every, fleetd });
}
