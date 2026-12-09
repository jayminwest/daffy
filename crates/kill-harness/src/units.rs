//! The harness's view of the units directory that agentd's test build
//! starts its children in (`agentd::processes`): which units run, how
//! often each started, the failpoint each was armed with, the stop of the
//! subagent when a run ends, and the kill of every unit left.

use std::fs::File;
use std::path::{Path, PathBuf};

use agentd::processes::{ARMED, LOCK, PID, STARTS, SUBAGENT_SCRIPT, SUBSESSION_SCRIPT};
use anyhow::{Result, bail};
use daffy_core::children::SUB_UNIT;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

use crate::script;

pub struct Units {
    pub dir: PathBuf,
}

impl Units {
    /// The directory `dir`, with the children's scripts in it.
    ///
    /// # Errors
    ///
    /// The directory or a script cannot be written.
    pub fn make(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join(SUBSESSION_SCRIPT), script::subsession().to_string())?;
        std::fs::write(dir.join(SUBAGENT_SCRIPT), script::subagent().to_string())?;
        Ok(Self { dir: dir.to_owned() })
    }

    /// The directory of unit `name`.
    #[must_use]
    pub fn of(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Whether unit `name` runs: its lock is held.
    #[must_use]
    pub fn runs(&self, name: &str) -> bool {
        File::open(self.of(name).join(LOCK)).is_ok_and(|f| f.try_lock().is_err())
    }

    /// Every unit that runs.
    #[must_use]
    pub fn running(&self) -> Vec<String> {
        let names = std::fs::read_dir(&self.dir).into_iter().flatten().flatten();
        let names = names.filter(|e| e.path().is_dir());
        names
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| self.runs(n))
            .collect()
    }

    /// How many times unit `name` started.
    #[must_use]
    pub fn starts(&self, name: &str) -> usize {
        std::fs::read_to_string(self.of(name).join(STARTS)).map_or(0, |t| t.lines().count())
    }

    /// The failpoint unit `name` started with.
    #[must_use]
    pub fn armed(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.of(name).join(ARMED)).ok()
    }

    /// Whether a subsession's unit was started with a failpoint.
    #[must_use]
    pub fn subsession_armed(&self) -> bool {
        let names = std::fs::read_dir(&self.dir).into_iter().flatten().flatten();
        names
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .any(|n| n.starts_with(SUB_UNIT) && self.armed(&n).is_some())
    }

    /// Stops unit `name` as agentd stops it (`agentd::processes::stop_unit`):
    /// `SIGTERM`, then `SIGKILL` after `TERM_WAIT`, each to the process that
    /// `pid` names at each look. One that does not run is stopped.
    ///
    /// # Errors
    ///
    /// It still runs `KILL_WAIT` after the `SIGKILL`, or a signal failed.
    pub fn stop(&self, name: &str) -> Result<()> {
        if !agentd::processes::stop_unit(&self.of(name))? {
            let wait = agentd::processes::KILL_WAIT;
            bail!("unit {name} runs {}s after SIGKILL", wait.as_secs());
        }
        Ok(())
    }

    /// Sends `signal` to the process of unit `name`.
    fn signal(&self, name: &str, signal: Signal) {
        let pid = std::fs::read_to_string(self.of(name).join(PID));
        if let Some(pid) = pid.ok().and_then(|p| p.trim().parse().ok()) {
            let _ = kill(Pid::from_raw(pid), signal);
        }
    }

    /// Kills every unit that runs, as a stop of the VM does.
    pub fn kill_all(&self) {
        for name in self.running() {
            self.signal(&name, Signal::SIGKILL);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::process::{Command, Stdio};

    use super::*;

    /// A unit `name` in `units` as `agentd::processes` starts one: its
    /// process holds the locked file on its stdin.
    fn start(units: &Units, name: &str, armed: Option<&str>) {
        let dir = units.of(name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut lock = OpenOptions::new();
        let lock = lock.create(true).truncate(false).write(true).open(dir.join(LOCK)).unwrap();
        lock.lock().unwrap();
        let child = Command::new("sleep").arg("60").stdin(Stdio::from(lock)).spawn().unwrap();
        std::fs::write(dir.join(PID), child.id().to_string()).unwrap();
        if let Some(a) = armed {
            std::fs::write(dir.join(ARMED), a).unwrap();
        }
        std::thread::spawn(move || child.wait_with_output());
    }

    #[test]
    fn a_stop_ends_the_unit_and_one_that_does_not_run_is_stopped() {
        let root = tempfile::tempdir().unwrap();
        let units = Units { dir: root.path().to_owned() };
        start(&units, "daffy-child@child.service", None);
        assert!(units.runs("daffy-child@child.service"));
        units.stop("daffy-child@child.service").unwrap();
        assert!(!units.runs("daffy-child@child.service"));
        units.stop("daffy-child@child.service").unwrap();
        units.stop("daffy-child@other.service").unwrap();
    }

    #[test]
    fn only_a_subsession_unit_with_a_failpoint_is_armed() {
        let root = tempfile::tempdir().unwrap();
        let units = Units { dir: root.path().to_owned() };
        start(&units, "daffy-child@child.service", Some("before_commit:1"));
        start(&units, "daffy-sub-7", None);
        assert!(!units.subsession_armed());
        start(&units, "daffy-sub-8", Some("after_effect:2"));
        assert!(units.subsession_armed());
        units.kill_all();
    }
}
