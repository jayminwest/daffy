//! The checks after each stop of a procedure runner (`fleetd/procedures.md`,
//! "Tests", the kill harness): a `Done` entry never changes (invariant
//! 10) in any epoch, no `execute` reaches the backend twice in one epoch,
//! none reaches the gateway before its entry is `Started`, and no `Done`
//! agent call has a second log: after a restart, an epoch's logs are its
//! own (`RunPath`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::{Result, bail};
use daffy_core::procedure::attribution::RunPath;
use daffy_core::procedure::journal::{CallKind, Done, Entry, RunId};
use daffy_core::procedure::runs;

use super::fleet::ProcFleet;
use crate::fleet::hold;

/// What the checks keep between stops.
#[derive(Default)]
pub struct Checker {
    /// Each `Done` entry as first seen, by epoch and call.
    done: BTreeMap<(u32, u32), Done>,
    /// The root of each pass so far: its calls' data directories.
    pub roots: Vec<PathBuf>,
}

impl Checker {
    /// The checks on `fleet` now.
    ///
    /// # Errors
    ///
    /// The broken invariant.
    pub fn check(&mut self, fleet: &ProcFleet) -> Result<()> {
        let run = fleet.run();
        let journal = journals(fleet, run)?;
        self.done_never_changes(&journal)?;
        let seen = hold(&fleet.seen);
        if let Some(e) = seen.errors.first() {
            bail!("{e}");
        }
        let mut keys = BTreeSet::new();
        let mut effects = BTreeSet::new();
        for s in &seen.sent {
            if !keys.insert(&s.key) || !effects.insert((s.epoch, &s.tool, &s.args_hash)) {
                bail!(
                    "execute {} ({}) reached the backend twice in epoch {}",
                    s.key,
                    s.tool,
                    s.epoch
                );
            }
        }
        drop(seen);
        let logs = self.logs(run)?;
        for (epoch, e) in journal.iter().filter(|(_, e)| e.kind == CallKind::Agent) {
            if e.done.is_none() {
                continue;
            }
            let made: Vec<u32> = logs
                .iter()
                .filter(|(at, n, _)| (*at, *n) == (*epoch, e.n))
                .map(|(_, _, k)| *k)
                .collect();
            if made.iter().filter(|k| **k == e.tries).count() != 1
                || made.iter().any(|k| *k > e.tries)
            {
                let log = RunPath::Call { run, epoch: *epoch, n: e.n, k: e.tries };
                bail!(
                    "agent call {} of epoch {epoch} is Done with log {log}, but its logs are {made:?}: a Done call has a second log",
                    e.n
                );
            }
        }
        Ok(())
    }

    /// Invariant 10 in every epoch: a `Done` entry stays as first seen.
    fn done_never_changes(&mut self, journal: &[(u32, Entry)]) -> Result<()> {
        let now: BTreeMap<(u32, u32), &Done> = journal
            .iter()
            .filter_map(|(epoch, e)| e.done.as_ref().map(|d| ((*epoch, e.n), d)))
            .collect();
        for ((epoch, n), before) in &self.done {
            match now.get(&(*epoch, *n)) {
                Some(d) if *d == before => {}
                Some(d) => bail!(
                    "invariant 10: Done call {n} of epoch {epoch} changed from {before:?} to {d:?}"
                ),
                None => bail!("invariant 10: Done call {n} of epoch {epoch} is no longer Done"),
            }
        }
        for (at, d) in now {
            self.done.entry(at).or_insert_with(|| d.clone());
        }
        Ok(())
    }

    /// `(epoch, n, k)` of each call log (`<root>/<path>/agent.db`) of
    /// every pass.
    fn logs(&self, run: RunId) -> Result<Vec<(u32, u32, u32)>> {
        let mut out = Vec::new();
        for root in &self.roots {
            let Ok(dir) = std::fs::read_dir(root.join(RunPath::Script(run).to_string())) else {
                continue;
            };
            for entry in dir {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let Some(RunPath::Call { epoch, n, k, .. }) =
                    RunPath::parse(&format!("{}/{name}", RunPath::Script(run)))
                else {
                    continue;
                };
                if entry.path().join(agentd::startup::DB).exists() {
                    out.push((epoch, n, k));
                }
            }
        }
        Ok(out)
    }
}

/// Every epoch's journal so far, by epoch then `n`.
fn journals(fleet: &ProcFleet, run: RunId) -> Result<Vec<(u32, Entry)>> {
    let db = hold(&fleet.db);
    let mut out = Vec::new();
    for epoch in 1..=runs::epoch(db.db(), run)? {
        out.extend(runs::journal(db.db(), run, epoch)?.into_iter().map(|e| (epoch, e)));
    }
    Ok(out)
}
