//! The procedure runs of the kill harness (`fleetd/procedures.md`, "Tests",
//! daffy-40e261): the scripted run is a procedure ([`SCRIPT`]) with agent
//! calls, steps and `execute`s, on the real `agentd proc` and `agentd
//! proc-call` of the test build, against a fake fleetd on the real journal
//! core ([`fleet`]). Each pass may arm one failpoint, in the runner (around
//! each report to fleetd: before it, after its commit, before and after a
//! call's `done`) or in its first agent call's loop. A pass killed is lost:
//! its VM dies (every process of its calls is killed) and the next pass
//! resumes on a new disk; every other armed run has `on_lost = restart`,
//! so its next pass runs the script from the top in a new epoch, whose
//! calls' logs have paths of their own. The first pass of such a run always
//! dies where its epoch has a call ([`Rng::proc_restart`]), so every run of
//! the harness sees a restart whatever the seed. The checks ([`check`]) run
//! after each stop; the last pass must give the result of a run with no
//! kill.

mod check;
mod fleet;

use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde_json::Value;

use crate::rng::Rng;
use crate::run::Bins;

/// The procedure: two agent calls (one beside an `execute`, with
/// `limits.parallel = 2`), two steps and two `execute`s, a seeded
/// `Math.random`, and `on_lost = ON_LOST` (`resume` or `restart`).
pub const SCRIPT: &str = r#"export const meta = {
  name: "kill",
  on_lost: "ON_LOST",
  limits: { max_passes: 10, parallel: 2 },
};
export default async function (input) {
  const a = await agent({ prompt: "first", definition: "worker" });
  const roll = await step("roll", () => Math.floor(Math.random() * 1000));
  const [b, sum] = await Promise.all([
    agent({ prompt: "second", definition: "worker" }),
    execute("kill.add", { a: roll, b: 1 }),
  ]);
  console.log("rolled " + roll);
  const echo = await execute("kill.echo", { text: "echo " + sum });
  const last = await step("last", () => echo + "!");
  return { a: a.text, b: b.text, roll, sum, echo, last };
}
"#;

/// Kills per run at most; then a pass with none ends it.
const PER_RUN: u32 = 4;
/// A pass with no progress this long fails the run.
const HANG: Duration = Duration::from_secs(60);

/// What the procedure runs did.
#[derive(Default)]
pub struct Done {
    pub runs: u32,
    pub kills: u32,
    /// Kills of the runner.
    pub runner: u32,
    /// Kills of an agent call's process.
    pub calls: u32,
    /// `execute`s sent again and answered from the gateway's record.
    pub resent: u32,
    /// New epochs that `on_lost = restart` started.
    pub restarts: u32,
}

/// A failure, with the failpoints of its run and its files.
pub struct Failed {
    pub error: anyhow::Error,
    pub failpoints: Vec<String>,
    pub root: Option<std::path::PathBuf>,
}

/// Procedure runs until `want` kills; the first run has none and gives
/// the result every later run must give.
///
/// # Errors
///
/// [`Failed`].
pub fn kills(bins: &Bins, rng: &mut Rng, want: u32) -> Result<Done, Failed> {
    let mut done = Done::default();
    let mut reference: Option<Value> = None;
    while done.kills < want || reference.is_none() {
        done.runs += 1;
        let dir = tempfile::Builder::new()
            .prefix("daffy-kill-proc-")
            .tempdir()
            .map_err(|e| Failed { error: e.into(), failpoints: Vec::new(), root: None })?;
        let mut failpoints = Vec::new();
        let armed = reference.is_some();
        let restart = armed && done.runs.is_multiple_of(2);
        let on_lost = if restart { "restart" } else { "resume" };
        failpoints.push(format!("on_lost {on_lost}"));
        let script = SCRIPT.replace("ON_LOST", on_lost);
        match one(bins, rng, dir.path(), (&script, armed, restart), &mut done, &mut failpoints) {
            Ok(result) => match &reference {
                None => reference = Some(result),
                Some(r) if *r == result => {}
                Some(r) => {
                    let error = anyhow!("the run gave {result}; a run with no kill gave {r}");
                    return Err(Failed { error, failpoints, root: Some(dir.keep()) });
                }
            },
            Err(error) => return Err(Failed { error, failpoints, root: Some(dir.keep()) }),
        }
    }
    if done.runner == 0 || done.calls == 0 || done.restarts == 0 {
        let error = anyhow!(
            "{} kills of the procedure runner, {} of an agent call and {} restarts; each needs \
             one. hint: the picks must land (crates/kill-harness/src/rng.rs, RUNNER_HITS, \
             CALL_HITS), and the first pass of a run with on_lost = restart must die where its \
             epoch has a call (RESTART_SURE, not before_report:1)",
            done.runner,
            done.calls,
            done.restarts
        );
        return Err(Failed { error, failpoints: Vec::new(), root: None });
    }
    Ok(done)
}

/// One run of `script` to its end, with kills when `armed` (`on_lost =
/// restart` when `restart`): its result.
fn one(
    bins: &Bins,
    rng: &mut Rng,
    dir: &Path,
    (script, armed, restart): (&str, bool, bool),
    done: &mut Done,
    failpoints: &mut Vec<String>,
) -> Result<Value> {
    std::fs::create_dir_all(dir.join("home"))?;
    std::fs::write(dir.join("script.json"), "[]")?;
    let fleet = fleet::ProcFleet::start(dir, script)?;
    let mut checker = check::Checker::default();
    let mut kills = 0;
    loop {
        let pass = fleet.next_pass()?;
        let root = dir.join(format!("p{pass}"));
        checker.roots.push(root.clone());
        let pick = pass_failpoint(rng, armed, restart, kills);
        failpoints.push(match &pick {
            Some((true, f)) => format!("p{pass} call {f}"),
            Some((false, f)) => format!("p{pass} runner {f}"),
            None => format!("p{pass} none"),
        });
        let status = pass_once(bins, dir, &fleet.url, &root, pick.as_ref())?;
        kill_calls(&root);
        let calls_killed = crashed_calls(&root, fleet.run().0);
        done.calls += calls_killed;
        done.kills += calls_killed;
        if status.signal() == Some(Signal::SIGKILL as i32) {
            kills += 1;
            done.runner += 1;
            done.kills += 1;
            let epoch = fleet.epoch()?;
            fleet.lose("the kill harness killed its runner")?;
            // A restart is the run queued again in a new epoch: one whose
            // epoch had a call, or it keeps its epoch whatever on_lost says.
            done.restarts += fleet.epoch()?.saturating_sub(epoch);
            checker.check(&fleet).context("after a kill")?;
            continue;
        }
        if !status.success() {
            bail!(
                "agentd proc exited {status}; see {}",
                dir.join(format!("p{pass}.stderr")).display()
            );
        }
        checker.check(&fleet).context("at the end")?;
        done.resent += fleet.seen.lock().map_or(0, |s| s.resent);
        let (status, result, error) = fleet::outcome(&fleet)?;
        if status != "succeeded" {
            bail!("the run ended {status}: {}", error.unwrap_or_default());
        }
        return result.ok_or_else(|| anyhow!("the run succeeded with no result"));
    }
}

/// The failpoint of one pass: none once the run killed its runner
/// [`PER_RUN`] times, and the first pass of a run with `on_lost = restart`
/// dies where its epoch has a call, so the run restarts whatever the seed
/// picks. Every other pass takes the seeded pick.
fn pass_failpoint(rng: &mut Rng, armed: bool, restart: bool, kills: u32) -> Option<(bool, String)> {
    if !armed || kills >= PER_RUN {
        return None;
    }
    if restart && kills == 0 {
        return Some(rng.proc_restart());
    }
    Some(rng.proc_failpoint())
}

/// One pass of `agentd proc` to its exit, with `pick` armed.
fn pass_once(
    bins: &Bins,
    dir: &Path,
    url: &str,
    root: &Path,
    pick: Option<&(bool, String)>,
) -> Result<std::process::ExitStatus> {
    let pass = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stderr = std::fs::File::create(dir.join(format!("{pass}.stderr")))?;
    let mut cmd = Command::new(&bins.agentd);
    cmd.args(["proc", "--fleetd", url, "--root"])
        .arg(root)
        .env("HOME", dir.join("home"))
        .env(agentd::SCRIPT_VAR, dir.join("script.json"))
        .env_remove(daffy_core::failpoint::VAR)
        .env_remove(agentd::proc::call::CALL_FAILPOINT_VAR)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr);
    match pick {
        Some((true, f)) => cmd.env(agentd::proc::call::CALL_FAILPOINT_VAR, f),
        Some((false, f)) => cmd.env(daffy_core::failpoint::VAR, f),
        None => &mut cmd,
    };
    let mut child = cmd.spawn().with_context(|| format!("cannot run {}", bins.agentd.display()))?;
    let deadline = Instant::now() + HANG;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            kill_calls(root);
            bail!("agentd proc ran past {}s", HANG.as_secs());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The pass's VM dies: every agent call process still running under
/// `root` (each in a process group of its own) is killed.
fn kill_calls(root: &Path) {
    let Ok(out) = Command::new("ps").args(["-axo", "pgid=,command="]).output() else { return };
    let root = root.to_string_lossy();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let line = line.trim();
        let Some((pgid, command)) = line.split_once(' ') else { continue };
        if command.contains("proc-call")
            && command.contains(root.as_ref())
            && let Ok(pgid) = pgid.trim().parse::<i32>()
        {
            let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
        }
    }
}

/// The agent calls of this pass that a failpoint killed: a log with no
/// result file.
fn crashed_calls(root: &Path, run: u64) -> u32 {
    let Ok(dir) = std::fs::read_dir(root.join(format!("run-{run}"))) else { return 0 };
    let crashed = dir
        .filter_map(Result::ok)
        .filter(|e| e.path().join(agentd::startup::DB).exists())
        .filter(|e| !e.path().join(agentd::subsession::RESULT).exists())
        .count();
    u32::try_from(crashed).unwrap_or(0)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
