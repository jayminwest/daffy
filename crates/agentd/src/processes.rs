//! The kill harness's units: in a `failpoints` build, `DAFFY_UNITS=<dir>`
//! replaces systemd with [`Processes`] (`crates/kill-harness`). Each
//! subsession and subagent unit is a process of this binary that agentd
//! starts and that outlives agentd, as a systemd unit does. The harness
//! has no systemd: macOS, and Linux in a container.
//!
//! Each unit has a directory `<dir>/<unit>/`:
//!
//! - [`LOCK`]: the unit's stdin, locked before it starts. The lock is held
//!   while a process of the unit lives (a zombie holds none), so a unit
//!   runs while the file is locked.
//! - [`PID`]: its process, for a stop or a freeze (`SIGSTOP`). agentd
//!   writes it after the start, and the unit's process writes its own as
//!   it starts ([`PID_VAR`], [`record_pid`]): an agentd killed between the
//!   start and its write left the file naming a process that is gone
//!   (daffy-730f1b).
//! - [`STARTS`]: one line per start: at most one is invariant 3 of
//!   `core/children.md`.
//! - [`ARMED`]: the failpoint it was started with, if any.
//! - `script.json`, its state, and `effects.log`: the unit's scripted model
//!   (a copy of [`SUBSESSION_SCRIPT`] or [`SUBAGENT_SCRIPT`] in `<dir>`)
//!   and its effects log, as the harness gives agentd its own.
//!
//! `DAFFY_SUB_FAILPOINT` arms the first subsession that this agentd starts
//! with that failpoint. `DAFFY_CHILD_FAILPOINT=<failpoint>[,<failpoint>...]`
//! arms the subagent's starts by this agentd, in turn; a start past the
//! list gets none. No other unit gets one.
//!
//! A subagent unit whose process a `SIGKILL` ended (a failpoint) starts
//! again at once, unless a stop ended it, as `daffy-child@` has `Restart=always`
//! (`agentd/vm.md`). This agentd restarts it while it lives; once it is
//! gone, its next start does (`children::watch`).
//!
//! A stop ([`stop_unit`]) sends `SIGTERM`, then `SIGKILL` after
//! [`TERM_WAIT`], and reads [`PID`] again at each look, so it reaches the
//! process that holds the lock even when the file named another at first.
//! It ends within [`TERM_WAIT`] + [`KILL_WAIT`], well within the harness's
//! 30 s with no progress.

use std::fs::File;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

/// The environment variable that names the units directory.
pub const VAR: &str = "DAFFY_UNITS";
/// The failpoint of the first subsession unit agentd starts.
pub const SUB_FAILPOINT_VAR: &str = "DAFFY_SUB_FAILPOINT";
/// The failpoints of the subagent unit's starts, comma-separated.
pub const CHILD_FAILPOINT_VAR: &str = "DAFFY_CHILD_FAILPOINT";
/// The script of every subsession, in the units directory.
pub const SUBSESSION_SCRIPT: &str = "subsession.json";
/// The script of every subagent, in the units directory.
pub const SUBAGENT_SCRIPT: &str = "subagent.json";
/// A unit's lock file.
pub const LOCK: &str = "lock";
/// A unit's process id.
pub const PID: &str = "pid";
/// One line per start of a unit.
pub const STARTS: &str = "starts";
/// The failpoint a unit last started with.
pub const ARMED: &str = "armed";
/// A unit's stderr.
pub const STDERR: &str = "stderr";
/// The environment variable that names a unit's [`PID`] file: its
/// process writes its own pid there as it starts ([`record_pid`]).
pub const PID_VAR: &str = "DAFFY_UNIT_PID";

/// How long a stop waits for a unit after `SIGTERM`: the default
/// `loop.stop_grace` (10 s) and 2 s, so an agentd that stops cleanly does.
/// systemd waits `TimeoutStopSec` (`agentd/vm.md`); this is shorter, so a
/// stop ends well within the harness's 30 s.
pub const TERM_WAIT: Duration = Duration::from_secs(12);
/// How long a stop waits for a unit after `SIGKILL`.
pub const KILL_WAIT: Duration = Duration::from_secs(5);
/// How often a stop looks at the unit.
const LOOK: Duration = Duration::from_millis(10);

/// Whether the unit in directory `unit` runs: its [`LOCK`] is held.
///
/// # Errors
///
/// The lock file cannot be opened or tried.
pub fn unit_runs(unit: &Path) -> io::Result<bool> {
    let file = match File::open(unit.join(LOCK)) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// The process that the [`PID`] file of the unit in `unit` names, if any.
#[must_use]
pub fn read_pid(unit: &Path) -> Option<Pid> {
    let text = std::fs::read_to_string(unit.join(PID)).ok()?;
    let pid: i32 = text.trim().parse().ok()?;
    (pid > 0).then_some(Pid::from_raw(pid))
}

/// Writes this process's pid to the file that [`PID_VAR`] names, if it is
/// set: a unit's process records itself. Best effort: agentd writes the
/// file too.
pub fn record_pid() {
    if let Some(path) = std::env::var_os(PID_VAR) {
        let _ = write_pid(Path::new(&path), std::process::id());
    }
}

/// `pid` into `path`, through a rename of a temp file of its own.
fn write_pid(path: &Path, pid: u32) -> io::Result<()> {
    let tmp = path.with_extension(format!("{pid}.tmp"));
    std::fs::write(&tmp, pid.to_string())?;
    std::fs::rename(tmp, path)
}

/// Stops the unit in directory `unit` as a stop of its service does:
/// `SIGTERM` (and `SIGCONT`, for a frozen one), then `SIGKILL` after
/// [`TERM_WAIT`]. `Ok(false)`: it still runs [`KILL_WAIT`] after that. One
/// that does not run is stopped.
///
/// # Errors
///
/// The lock cannot be tried, or a signal cannot be sent.
pub fn stop_unit(unit: &Path) -> io::Result<bool> {
    stop_within(unit, TERM_WAIT, KILL_WAIT)
}

fn stop_within(unit: &Path, term_wait: Duration, kill_wait: Duration) -> io::Result<bool> {
    if signalled_gone(unit, Signal::SIGTERM, term_wait)? {
        return Ok(true);
    }
    signalled_gone(unit, Signal::SIGKILL, kill_wait)
}

/// Sends `sig` to the unit's process and waits up to `wait` for the unit
/// to be gone. Each look reads [`PID`] again, and a process it names that
/// did not get `sig` yet gets it.
fn signalled_gone(unit: &Path, sig: Signal, wait: Duration) -> io::Result<bool> {
    let start = Instant::now();
    let mut sent: Option<Pid> = None;
    while unit_runs(unit)? {
        if start.elapsed() >= wait {
            return Ok(false);
        }
        if let Some(pid) = read_pid(unit).filter(|p| Some(*p) != sent) {
            send(pid, sig)?;
            send(pid, Signal::SIGCONT)?;
            sent = Some(pid);
        }
        std::thread::sleep(LOOK);
    }
    Ok(true)
}

/// `signal` to `pid`. A process that is gone, or one that is not ours (a
/// stale pid that another user's process reuses), is no failure.
fn send(pid: Pid, signal: Signal) -> io::Result<()> {
    match kill(pid, signal) {
        Ok(()) | Err(nix::errno::Errno::ESRCH | nix::errno::Errno::EPERM) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(feature = "failpoints")]
pub use armed::{Processes, wire};

#[cfg(feature = "failpoints")]
mod armed {
    use std::collections::{BTreeSet, VecDeque};
    use std::ffi::OsString;
    use std::fs::{File, OpenOptions};
    use std::io::{self, Write as _};
    use std::os::unix::process::ExitStatusExt as _;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    use daffy_core::background::{Outcome, SubUnit, Unit, UnitState, Units};
    use daffy_core::children::subagent;
    use daffy_core::tools::ToolUser;
    use nix::sys::signal::Signal;
    use nix::unistd::Pid;

    use super::{ARMED, CHILD_FAILPOINT_VAR, LOCK, PID, STARTS, STDERR, SUB_FAILPOINT_VAR};
    use super::{PID_VAR, SUBAGENT_SCRIPT, SUBSESSION_SCRIPT, VAR, send};
    use crate::definition::Env;

    /// [`Units`] as processes, for the kill harness.
    #[derive(Debug)]
    pub struct Processes {
        dir: PathBuf,
        /// The agent's data directory: its subagents' are under it.
        data: PathBuf,
        fleetd: Option<String>,
        /// The failpoint of the next subsession; taken by its start.
        armed: Mutex<Option<String>>,
        /// The subagent's restarts after a kill (`Restart=always`).
        again: Restarts,
    }

    /// What the restart of a subagent unit needs; shared with the threads
    /// that wait on its processes.
    #[derive(Debug, Clone)]
    struct Restarts {
        dir: PathBuf,
        /// The failpoints of the subagent's next starts; each start takes one.
        armed: Arc<Mutex<VecDeque<String>>>,
        /// The units a stop ends: none of them starts again.
        stopping: Arc<Mutex<BTreeSet<String>>>,
    }

    fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `env`, with `DAFFY_UNITS` set its units [`Processes`] for the agent
    /// at `data`. A subsession starts no unit, so it gets none. First, a
    /// unit's process records its own pid ([`super::record_pid`]).
    #[must_use]
    pub fn wire(
        mut env: Env,
        data: &Path,
        fleetd: Option<&str>,
        subsession: &Option<crate::subsession::Prepared>,
    ) -> Env {
        super::record_pid();
        let Some(dir) = std::env::var_os(VAR).filter(|_| subsession.is_none()) else { return env };
        let dir = PathBuf::from(dir);
        let armed = Mutex::new(std::env::var(SUB_FAILPOINT_VAR).ok());
        let child = std::env::var(CHILD_FAILPOINT_VAR).unwrap_or_default();
        let child = child.split(',').filter(|f| !f.is_empty()).map(str::to_owned).collect();
        let again = Restarts {
            dir: dir.clone(),
            armed: Arc::new(Mutex::new(child)),
            stopping: Arc::default(),
        };
        let fleetd = fleetd.map(str::to_owned);
        let units = Processes { dir, data: data.to_owned(), fleetd, armed, again };
        env.units = Some(Arc::new(units));
        env
    }

    impl Processes {
        fn unit_dir(&self, name: &str) -> PathBuf {
            self.dir.join(name)
        }

        /// The process of unit `name`, if it runs.
        fn pid(&self, name: &str) -> io::Result<Option<Pid>> {
            if self.state(name, ToolUser::Agentd)? == UnitState::Gone {
                return Ok(None);
            }
            let text = std::fs::read_to_string(self.unit_dir(name).join(PID))?;
            let pid = text.trim().parse().map_err(io::Error::other)?;
            Ok(Some(Pid::from_raw(pid)))
        }
    }

    /// Starts unit `name` in `dir`: this binary with `args`, on a copy of
    /// `script`, with `failpoint` armed.
    fn launch(
        dir: &Path,
        name: &str,
        args: &[OsString],
        script: &str,
        failpoint: Option<&str>,
    ) -> io::Result<Child> {
        let unit = dir.join(name);
        std::fs::create_dir_all(&unit)?;
        let copy = unit.join("script.json");
        if !copy.exists() {
            std::fs::copy(dir.join(script), &copy)?;
        }
        let mut starts = OpenOptions::new().create(true).append(true).open(unit.join(STARTS))?;
        starts.write_all(b"start\n")?;
        if let Some(f) = failpoint {
            std::fs::write(unit.join(ARMED), f)?;
        }
        let lock: File =
            OpenOptions::new().create(true).truncate(false).write(true).open(unit.join(LOCK))?;
        lock.lock()?;
        let stderr = OpenOptions::new().create(true).append(true).open(unit.join(STDERR))?;
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.args(args)
            .env(crate::SCRIPT_VAR, &copy)
            .env(daffy_core::failpoint::EFFECTS_VAR, unit.join("effects.log"))
            .env(PID_VAR, unit.join(PID))
            .env_remove(SUB_FAILPOINT_VAR)
            .env_remove(CHILD_FAILPOINT_VAR)
            .stdin(Stdio::from(lock))
            .stdout(Stdio::null())
            .stderr(stderr);
        match failpoint {
            Some(f) => cmd.env(daffy_core::failpoint::VAR, f),
            None => cmd.env_remove(daffy_core::failpoint::VAR),
        };
        let child = cmd.spawn()?;
        let tmp = unit.join("pid.tmp");
        std::fs::write(&tmp, child.id().to_string())?;
        std::fs::rename(tmp, unit.join(PID))?;
        Ok(child)
    }

    impl Restarts {
        /// Starts the subagent unit `name` with the next failpoint, and
        /// starts it again each time a `SIGKILL` ends it, until a stop.
        fn start(&self, name: &str, args: Vec<OsString>) -> io::Result<()> {
            let armed = locked(&self.armed).pop_front();
            let mut child = launch(&self.dir, name, &args, SUBAGENT_SCRIPT, armed.as_deref())?;
            let me = self.clone();
            let name = name.to_owned();
            std::thread::spawn(move || {
                // Reaps it while this agentd lives; after that, init does.
                let killed = Some(Signal::SIGKILL as i32);
                while child.wait().is_ok_and(|s| s.signal() == killed) {
                    let stopping = locked(&me.stopping);
                    if stopping.contains(&name) {
                        return;
                    }
                    let armed = locked(&me.armed).pop_front();
                    match launch(&me.dir, &name, &args, SUBAGENT_SCRIPT, armed.as_deref()) {
                        Ok(c) => child = c,
                        Err(_) => return,
                    }
                }
            });
            Ok(())
        }
    }

    impl Units for Processes {
        fn start(&self, unit: &Unit) -> io::Result<()> {
            Err(io::Error::other(format!(
                "unit {}: the kill harness's units run no background job",
                unit.name
            )))
        }

        fn start_subsession(&self, unit: &SubUnit) -> io::Result<()> {
            if self.state(&unit.name, unit.user)? == UnitState::Running {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("unit {} already exists", unit.name),
                ));
            }
            let mut args: Vec<OsString> = vec!["subsession".into(), "--data".into()];
            args.push(unit.data.clone().into());
            if let Some(url) = &unit.fleetd {
                args.extend(["--fleetd".into(), url.into()]);
            }
            let armed = locked(&self.armed).take();
            let mut child =
                launch(&self.dir, &unit.name, &args, SUBSESSION_SCRIPT, armed.as_deref())?;
            // Reaps it while this agentd lives; after that, init does.
            std::thread::spawn(move || child.wait());
            Ok(())
        }

        fn start_subagent(&self, name: &str, user: ToolUser) -> io::Result<()> {
            let unit = subagent::unit(name);
            if self.state(&unit, user)? == UnitState::Running {
                return Ok(());
            }
            let data = self.data.join("children").join(name);
            let clock: Arc<dyn daffy_core::Clock> = Arc::new(daffy_core::SystemClock);
            let log = daffy_core::log::Store::open(&data.join(crate::startup::DB), clock);
            let parent = log.and_then(|l| l.agent()).map_err(io::Error::other)?.parent;
            let parent = parent.ok_or_else(|| io::Error::other(format!("{name} has no parent")))?;
            let mut args: Vec<OsString> = vec!["--data".into(), data.into()];
            args.extend(["--parent".into(), parent.into()]);
            if let Some(url) = &self.fleetd {
                args.extend(["--fleetd".into(), url.into()]);
            }
            self.again.start(&unit, args)
        }

        fn state(&self, name: &str, _user: ToolUser) -> io::Result<UnitState> {
            let file = match File::open(self.unit_dir(name).join(LOCK)) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(UnitState::Gone),
                Err(e) => return Err(e),
            };
            match file.try_lock() {
                Ok(()) => Ok(UnitState::Gone),
                Err(std::fs::TryLockError::WouldBlock) => Ok(UnitState::Running),
                Err(std::fs::TryLockError::Error(e)) => Err(e),
            }
        }

        /// No job runs here, so none failed.
        fn outcome(&self, _name: &str, _user: ToolUser) -> io::Result<Option<Outcome>> {
            Ok(None)
        }

        fn hold(&self, name: &str, _user: ToolUser, frozen: bool) -> io::Result<()> {
            let Some(pid) = self.pid(name)? else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("unit {name} is not loaded"),
                ));
            };
            send(pid, if frozen { Signal::SIGSTOP } else { Signal::SIGCONT })
        }

        /// [`super::stop_unit`]: it reads the pid again at each look, so a
        /// unit whose `pid` file named a gone process still stops.
        fn stop(&self, name: &str, _user: ToolUser) -> io::Result<()> {
            locked(&self.again.stopping).insert(name.to_owned());
            if super::stop_unit(&self.unit_dir(name))? {
                return Ok(());
            }
            Err(io::Error::other(format!("unit {name} did not stop")))
        }

        fn discard(&self, _name: &str, _user: ToolUser) -> io::Result<()> {
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "processes_tests.rs"]
mod tests;
