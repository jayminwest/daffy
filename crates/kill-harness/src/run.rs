//! One scripted run: a new agent made by `agentd init`, then agentd lives
//! until the script ends and every child has ended. Each life may have one
//! armed failpoint, one for the first subsession it starts and some for
//! its starts of the subagent ([`Armed`]); the checker runs after every
//! stop, and on the subagent's log whenever its unit is stopped. The
//! children's units outlive each life; the run's end stops the subagent.

use std::fs::{File, OpenOptions};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use daffy_core::children::subagent;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::Value as Json;

use crate::check::{Checker, Seen};
use crate::fleet::Fleet;
use crate::script::{self, ITEMS};
use crate::units::Units;
use crate::{EFFECTS, POISONED, SCRIPT, STATE};

/// The test build's binaries.
pub struct Bins {
    pub agentd: PathBuf,
    pub daffy: PathBuf,
}

/// How a life of agentd ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// Its failpoint killed it.
    Killed,
    /// The script ended and agentd stopped on SIGTERM.
    Finished,
}

/// A life with no progress this long checks for a pause.
const STALL: Duration = Duration::from_secs(3);
/// A life with no progress this long fails the run.
const HANG: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(10);
/// agentd's stderr, in the run's directory.
pub const STDERR: &str = "agentd.stderr";

/// The failpoints of one life of agentd.
#[derive(Debug, Default)]
pub struct Armed {
    /// agentd's own (`DAFFY_FAILPOINT`).
    pub agentd: Option<String>,
    /// Its first subsession's (`DAFFY_SUB_FAILPOINT`).
    pub sub: Option<String>,
    /// Its starts of the subagent's, in turn (`DAFFY_CHILD_FAILPOINT`).
    pub child: Option<String>,
}

impl std::fmt::Display for Armed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.agentd.as_deref().unwrap_or("none"))?;
        if let Some(s) = &self.sub {
            write!(f, "+sub {s}")?;
        }
        if let Some(c) = &self.child {
            write!(f, "+child {c}")?;
        }
        Ok(())
    }
}

pub struct Run<'a> {
    bins: &'a Bins,
    pub root: PathBuf,
    checker: Checker,
    /// The checker of the subagent's log.
    child: Checker,
    /// Whether each of [`ITEMS`] is in the log.
    sent: Vec<bool>,
    /// Items sent to wake an agent that idles before the script ends.
    nudges: u32,
    /// The fake fleetd that agentd replicates to (`--fleetd`), if on.
    fleet: Option<Fleet>,
    /// Where the children's units run (`agentd::processes`).
    pub units: Units,
    dir: Option<tempfile::TempDir>,
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        self.units.kill_all();
    }
}

/// `agentd init` on `root` with `failpoint` armed; its stderr is the
/// harness's.
fn init(bins: &Bins, root: &Path, failpoint: Option<&str>) -> Result<ExitStatus> {
    let mut cmd = Command::new(&bins.agentd);
    cmd.args(["init", "--data"]).arg(root).env("HOME", root.join("home"));
    match failpoint {
        Some(f) => cmd.env(daffy_core::failpoint::VAR, f),
        None => cmd.env_remove(daffy_core::failpoint::VAR),
    };
    cmd.stdout(Stdio::null())
        .status()
        .with_context(|| format!("cannot run {}", bins.agentd.display()))
}

impl<'a> Run<'a> {
    /// A new agent in a temp directory, with the script in place, made by
    /// a second `agentd init` after one killed at `init_kill` (a failpoint
    /// of its commits; one it never reaches makes the agent). Then an
    /// `agentd subsession` of it is killed at `sub_kill`
    /// ([`crate::subsession`]). `replicate`: every life pushes its log to a
    /// fake fleetd, and each stop checks the replica too.
    ///
    /// # Errors
    ///
    /// The directory, the fake fleetd or `agentd init` fails, or a kill
    /// left an `agent.db` that is not whole.
    pub fn new(bins: &'a Bins, replicate: bool, init_kill: &str, sub_kill: &str) -> Result<Self> {
        let dir = tempfile::Builder::new().prefix("daffy-kill-").tempdir()?;
        let root = dir.path().canonicalize()?;
        std::fs::create_dir(root.join("home"))?;
        std::fs::write(root.join(agentd::definition::FILE), script::DEFINITION)?;
        std::fs::write(root.join(SCRIPT), script::responses().to_string())?;
        let killed = init(bins, &root, Some(init_kill))?;
        if killed.signal() != Some(Signal::SIGKILL as i32) && !killed.success() {
            bail!("agentd init ({init_kill}) failed: {killed}");
        }
        crate::check::init::none_or_whole(&root)
            .map_err(|e| anyhow!("agentd init killed at {init_kill}: {e}"))?;
        if !root.join(agentd::startup::DB).exists() {
            let made = init(bins, &root, None)?;
            if !made.success() {
                bail!("agentd init failed after a kill at {init_kill}: {made}");
            }
        }
        crate::subsession::kill(bins, &root, sub_kill)?;
        let fleet = replicate.then(|| Fleet::start(&root.join("fleetd"))).transpose()?;
        let units = Units::make(&root.join("units"))?;
        let checker = Checker::new(&root, fleet.as_ref());
        let files = units.of(&subagent::unit(script::CHILD));
        let child = Checker::subagent(&child_dir(&root), &files, &root.join("home"));
        let sent = vec![false; ITEMS.len()];
        Ok(Self { bins, root, checker, child, sent, nudges: 0, fleet, units, dir: Some(dir) })
    }

    /// Keeps the run's directory (for a failure) and returns its path.
    pub fn keep(&mut self) -> PathBuf {
        if let Some(dir) = self.dir.take() {
            let _ = dir.keep();
        }
        self.root.clone()
    }

    /// Whether agentd replicates to a fake fleetd, whose gateway takes the
    /// `codemode` calls.
    #[must_use]
    pub fn replicates(&self) -> bool {
        self.fleet.is_some()
    }

    /// Runs the checker on the stopped agent; records which items arrived.
    /// Returns what the log shows of the compactions and the scripts.
    /// `finished`: the run ended, and its end stops the subagent. Then, or
    /// when its unit is stopped, the subagent's log is checked too: no
    /// process can write it until agentd starts again.
    ///
    /// # Errors
    ///
    /// Every broken invariant, one per line.
    pub fn check(&mut self, finished: bool) -> Result<Seen> {
        let seen = self.checker.check(&self.units, finished).map_err(|e| anyhow!(e.join("\n")))?;
        for (sent, item) in self.sent.iter_mut().zip(&ITEMS) {
            *sent = seen.items.iter().any(|b| b == item.text);
        }
        let unit = subagent::unit(script::CHILD);
        if finished {
            self.units.stop(&unit)?;
        }
        if !self.units.runs(&unit) && child_dir(&self.root).join(agentd::startup::DB).exists() {
            self.child.check(&self.units, finished).map_err(|e| {
                let lines: Vec<String> =
                    e.iter().map(|l| format!("subagent {}: {l}", script::CHILD)).collect();
                anyhow!(lines.join("\n"))
            })?;
        }
        Ok(seen)
    }

    /// Whether the subagent's agentd was killed: its unit started again.
    #[must_use]
    pub fn subagent_killed(&self) -> bool {
        self.units.starts(&subagent::unit(script::CHILD)) > 1
    }

    /// One life of agentd with `armed`, until it is killed or the script
    /// ends.
    ///
    /// # Errors
    ///
    /// agentd exits any other way, or makes no progress for [`HANG`].
    pub fn life(&mut self, armed: &Armed) -> Result<End> {
        let mut agentd = self.spawn(armed)?;
        let out = self.drive(&mut agentd, armed.agentd.is_some());
        if out.is_err() {
            let _ = agentd.kill();
            let _ = agentd.wait();
        }
        out
    }

    fn spawn(&self, armed: &Armed) -> Result<Child> {
        let log = self.root.join(STDERR);
        let stderr: File = OpenOptions::new().create(true).append(true).open(log)?;
        let mut cmd = Command::new(&self.bins.agentd);
        cmd.arg("--data")
            .arg(&self.root)
            .env("HOME", self.root.join("home"))
            .env(agentd::SCRIPT_VAR, self.root.join(SCRIPT))
            .env(daffy_core::failpoint::EFFECTS_VAR, self.root.join(EFFECTS))
            .env(agentd::processes::VAR, &self.units.dir)
            .env_remove(daffy_core::provider::KEY_VAR)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr);
        if let Some(fleet) = &self.fleet {
            cmd.arg("--fleetd").arg(&fleet.url);
        }
        let vars = [
            (daffy_core::failpoint::VAR, &armed.agentd),
            (agentd::processes::SUB_FAILPOINT_VAR, &armed.sub),
            (agentd::processes::CHILD_FAILPOINT_VAR, &armed.child),
        ];
        for (var, value) in vars {
            match value {
                Some(f) => cmd.env(var, f),
                None => cmd.env_remove(var),
            };
        }
        cmd.spawn().with_context(|| format!("cannot start {}", self.bins.agentd.display()))
    }

    fn drive(&mut self, agentd: &mut Child, armed: bool) -> Result<End> {
        let mut progress = (self.progress(), Instant::now());
        let mut stopping = false;
        // When the script ended and the replica first lagged the log.
        let mut lagged: Option<Instant> = None;
        // When the script ended and the children first had not.
        let mut unsettled: Option<Instant> = None;
        loop {
            if let Some(status) = agentd.try_wait()? {
                return self.ended(status, armed, stopping);
            }
            let now = self.progress();
            if now != progress.0 {
                progress = (now, Instant::now());
            }
            for (sent, item) in self.sent.iter_mut().zip(&ITEMS) {
                if !*sent && item.after <= now {
                    *sent = daffy(self.bins, &self.root, &["send", item.text]).is_some();
                }
            }
            let ran = now >= script::len() && self.sent.iter().all(|s| *s);
            let done = ran && self.settled();
            if ran && !done {
                // The nudges below keep the script moving: this is the hang.
                let since = *unsettled.get_or_insert_with(Instant::now);
                if since.elapsed() > HANG {
                    bail!(
                        "the children did not end in {}s after the script; units that run: \
                         {:?}{}",
                        HANG.as_secs(),
                        self.units.running(),
                        self.stderr_tail()
                    );
                }
            }
            let replicated = self.fleet.as_ref().is_none_or(Fleet::caught_up);
            if !stopping && done && !replicated {
                let since = *lagged.get_or_insert_with(Instant::now);
                if since.elapsed() > HANG {
                    bail!(
                        "the replica did not catch up with the log in {}s: {:?}{}",
                        HANG.as_secs(),
                        self.fleet.as_ref().and_then(Fleet::row),
                        self.stderr_tail()
                    );
                }
            }
            if !stopping && done && replicated {
                let status = daffy(self.bins, &self.root, &["status"]);
                if status.is_some_and(|s| s["activity"] == "idle") {
                    let pid = Pid::from_raw(i32::try_from(agentd.id()).unwrap_or(0));
                    kill(pid, Signal::SIGTERM)?;
                    stopping = true;
                }
            }
            let still = progress.1.elapsed();
            if still > STALL && !stopping && self.unstick()? {
                progress.1 = Instant::now();
            }
            if still > HANG {
                bail!(
                    "agentd made no progress for {}s at script step {now}{}{}",
                    HANG.as_secs(),
                    self.stall_view(),
                    self.stderr_tail()
                );
            }
            std::thread::sleep(POLL);
        }
    }

    /// Moves a stalled agent on: resumes a paused one and wakes an idle one.
    /// Whether it did either.
    fn unstick(&mut self) -> Result<bool> {
        let status = daffy(self.bins, &self.root, &["status"]);
        let activity = status.as_ref().map(|s| s["activity"].clone());
        let paused = status.as_ref().map(|s| s["paused"].clone());
        if let Some(paused) = paused.filter(|p| !p.is_null()) {
            // A poisoned model step pauses the agent, also during a
            // compaction (activity `compacting`); the operator resumes
            // it. Compactions that failed in a row ask for an
            // emergency compaction first.
            let reason = paused["reason"].as_str().unwrap_or_default();
            forget_poisoned(&self.root)?;
            if reason.contains("compact --emergency") {
                daffy(self.bins, &self.root, &["compact", "--emergency", "kill harness"]);
            }
            daffy(self.bins, &self.root, &["resume"]);
            return Ok(true);
        }
        if activity.as_ref().is_some_and(|a| a == "idle") {
            // A poisoned model step never asked for its response, so
            // the script is a turn behind its wakes: wake the agent.
            self.nudges += 1;
            let text = format!("kill harness: go on ({})", self.nudges);
            daffy(self.bins, &self.root, &["send", &text]);
            return Ok(true);
        }
        Ok(false)
    }

    fn ended(&self, status: ExitStatus, armed: bool, stopping: bool) -> Result<End> {
        if armed && status.signal() == Some(Signal::SIGKILL as i32) {
            return Ok(End::Killed);
        }
        if stopping && status.success() {
            return Ok(End::Finished);
        }
        bail!("agentd exited with {status}{}", self.stderr_tail())
    }

    /// Whether every child has ended: no subsession's unit runs, each
    /// subsession has its item in the log, and no `end_child` step is in
    /// flight. The subagent may run on: kills can poison the model step
    /// that calls `end_child`, and a compaction revokes it.
    fn settled(&self) -> bool {
        let child = subagent::unit(script::CHILD);
        if self.units.running().iter().any(|u| *u != child) {
            return false;
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
        let db = rusqlite::Connection::open_with_flags(self.root.join(agentd::startup::DB), flags);
        db.and_then(|db| db.query_row(SETTLED, [script::END_CHILD], |r| r.get::<_, bool>(0)))
            .unwrap_or(false)
    }

    /// How many responses the script has handed out.
    fn progress(&self) -> usize {
        let text = std::fs::read_to_string(self.root.join(STATE)).unwrap_or_default();
        let steps: std::collections::BTreeSet<u64> = text
            .lines()
            .filter_map(|l| serde_json::from_str::<Json>(l).ok()?["step_id"].as_u64())
            .collect();
        steps.len()
    }

    fn stderr_tail(&self) -> String {
        let text = std::fs::read_to_string(self.root.join(STDERR)).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let tail = lines[lines.len().saturating_sub(10)..].join("\n  ");
        if tail.is_empty() { String::new() } else { format!("\nagentd stderr:\n  {tail}") }
    }

    /// What a stalled agent is doing (daffy-730f1b): `daffy status`'s
    /// activity, pause and step in flight, the units that run, and the
    /// subagent unit's stderr tail.
    fn stall_view(&self) -> String {
        let status = daffy(self.bins, &self.root, &["status"]);
        let field = |k: &str| status.as_ref().map_or(Json::Null, |s| s[k].clone());
        let unit = subagent::unit(script::CHILD);
        let text = std::fs::read_to_string(self.units.of(&unit).join(agentd::processes::STDERR));
        let text = text.unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let tail = lines[lines.len().saturating_sub(5)..].join("\n  ");
        format!(
            "\nstatus: activity {}, paused {}, step {}; units that run: {:?}\nsubagent \
             stderr:\n  {tail}",
            field("activity"),
            field("paused"),
            field("step"),
            self.units.running(),
        )
    }
}

/// Whether each subsession of the log has its item, and no step of the
/// `tool_use` id `?1` is in flight.
const SETTLED: &str = "SELECT NOT EXISTS(SELECT 1 FROM events s \
     WHERE s.kind = 'subsession_started' \
     AND NOT EXISTS(SELECT 1 FROM events i WHERE i.kind = 'inbox_received' \
     AND json_extract(i.payload, '$.source') = \
     'subsession:' || json_extract(s.payload, '$.step_id'))) \
     AND NOT EXISTS(SELECT 1 FROM events s WHERE s.kind = 'step_started' \
     AND json_extract(s.payload, '$.kind.call.tool_use_id') = ?1 \
     AND NOT EXISTS(SELECT 1 FROM events c WHERE c.kind = 'step_completed' \
     AND c.step_id = s.step_id))";

/// Gives the response of each poisoned model step to the next model
/// step, as a model asked again in the same context would: moves the
/// step's lines from [`STATE`] to [`POISONED`]. `provider::Script` hands
/// out responses in the order of the steps in [`STATE`], and a poisoned
/// step's response never reaches the context, so each later response
/// would go one model step early (a fork would get the agent's next
/// turn). Call it while the agent is paused: a poisoned model step
/// pauses it, so that step is the last one in [`STATE`].
fn forget_poisoned(root: &Path) -> Result<()> {
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
    let db = rusqlite::Connection::open_with_flags(root.join(agentd::startup::DB), flags)?;
    let poisoned: Vec<i64> = db
        .prepare(POISONED_MODEL)?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let path = root.join(STATE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let (gone, kept): (Vec<&str>, Vec<&str>) = text.lines().partition(|l| {
        serde_json::from_str::<Json>(l)
            .is_ok_and(|j| j["step_id"].as_i64().is_some_and(|id| poisoned.contains(&id)))
    });
    if gone.is_empty() {
        return Ok(());
    }
    let lines = |l: &[&str]| l.iter().flat_map(|l| [*l, "\n"]).collect::<String>();
    let mut out = OpenOptions::new().create(true).append(true).open(root.join(POISONED))?;
    std::io::Write::write_all(&mut out, lines(&gone).as_bytes())?;
    std::fs::write(&path, lines(&kept))?;
    Ok(())
}

/// The `step_id` of each poisoned model step.
const POISONED_MODEL: &str = "SELECT DISTINCT p.step_id FROM events p \
     JOIN events s ON s.step_id = p.step_id AND s.kind = 'step_started' \
     WHERE p.kind = 'step_poisoned' AND json_extract(s.payload, '$.kind.type') = 'model'";

/// The subagent's data directory, in the agent's at `root`.
fn child_dir(root: &Path) -> PathBuf {
    root.join("children").join(script::CHILD)
}

/// `daffy <args> --json --data <root>`: the JSON answer, `None` on a failure.
fn daffy(bins: &Bins, root: &Path, args: &[&str]) -> Option<Json> {
    let out = Command::new(&bins.daffy)
        .args(args)
        .arg("--json")
        .arg("--data")
        .arg(root)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let json: Json = serde_json::from_slice(&out.stdout).ok()?;
    (out.status.success() && json["success"] == true).then_some(json)
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
