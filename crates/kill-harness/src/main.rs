//! The kill harness (`spec/milestones.md`, "Test setup"; O25). It runs the
//! scripted agent on a test build of agentd (feature `failpoints`), kills it
//! at failpoints picked by a seeded RNG, restarts it, and checks the log
//! after each stop. Every second run replicates to a fake fleetd
//! ([`fleet`]), and each stop checks its replica too. That fleetd's gateway
//! ([`gateway`]) takes the run's `codemode` calls, and its failpoints are
//! picked as well. The agent's subsessions and subagent run as processes
//! ([`units`]) that outlive each kill, and each stop checks the invariants
//! of `core/children.md`. Each run loses its first subsession to a
//! failpoint that every subsession reaches, and kills the subagent's
//! agentd at a commit of its first start, then at any point of the next
//! life; after that, one life in two arms each again. The subagent's
//! log gets the checks of the agent's whenever its unit is stopped, and
//! at the end of the run. Each run first kills an `agentd init` at one of its
//! commits, then an `agentd subsession` of the agent ([`subsession`]), and
//! checks that each left no `agent.db` or a whole one. After the agent's
//! kills, procedure runs are killed in their runner and agent calls
//! ([`proc`]). A failure prints the seed, so the run repeats.
//!
//! ```text
//! cargo xtask kill [--kills N] [--proc-kills N] [--seed S]     # builds the test binaries, then runs
//! kill-harness --kills 50 [--proc-kills N] [--seed S] [--budget SECS] [--bins DIR]
//! ```
//!
//! `--bins` is where `agentd` and `daffy` of the test build are; the
//! default is this binary's directory.

#![expect(clippy::print_stdout, clippy::print_stderr, reason = "a terminal tool")]

mod check;
mod fleet;
mod gateway;
mod http;
mod proc;
mod rng;
mod run;
mod script;
mod subsession;
mod units;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};

use crate::rng::Rng;
use crate::run::{Armed, Bins, End, Run};

/// The effects log, in the run's directory.
pub const EFFECTS: &str = "effects.log";
/// The scripted responses, in the run's directory.
pub const SCRIPT: &str = "script.json";
/// The script's step order (`provider::Script`).
pub const STATE: &str = "script.json.state";
/// The lines of [`STATE`] of the poisoned model steps, moved out so the
/// next model step gets their response (`run::forget_poisoned`).
pub const POISONED: &str = "script.json.poisoned";

struct Args {
    kills: u32,
    /// Kills of procedure runs, after the agent's ([`proc`]).
    proc_kills: u32,
    seed: u64,
    budget: Option<Duration>,
    bins: PathBuf,
}

fn args() -> Result<Args> {
    let mut a =
        Args { kills: 50, proc_kills: PROC_KILLS, seed: 0, budget: None, bins: PathBuf::new() };
    let mut seed = None;
    let mut bins = None;
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().with_context(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--kills" => a.kills = value()?.parse().context("--kills takes a number")?,
            "--seed" => seed = Some(value()?.parse().context("--seed takes a number")?),
            "--proc-kills" => {
                a.proc_kills = value()?.parse().context("--proc-kills takes a number")?;
            }
            "--budget" => {
                a.budget =
                    Some(Duration::from_secs(value()?.parse().context("--budget takes seconds")?));
            }
            "--bins" => bins = Some(PathBuf::from(value()?)),
            other => bail!(
                "unknown flag {other}; usage: kill-harness [--kills N] [--proc-kills N] [--seed S] [--budget SECS] [--bins DIR]"
            ),
        }
    }
    a.seed = seed.unwrap_or_else(|| {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        now.map_or(1, |d| u64::try_from(d.as_nanos() % u128::from(u64::MAX)).unwrap_or(1))
    });
    a.bins = match bins {
        Some(b) => b,
        None => std::env::current_exe()?.parent().map(PathBuf::from).unwrap_or_default(),
    };
    Ok(a)
}

/// Where a failure happened, for the report.
struct Failure {
    error: anyhow::Error,
    kills: u32,
    failpoints: Vec<String>,
    root: Option<PathBuf>,
}

fn main() -> ExitCode {
    let a = match args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("✗ {e:#}");
            return ExitCode::from(2);
        }
    };
    let start = Instant::now();
    match kills(&a) {
        Ok(done) => {
            let took = start.elapsed();
            if let Some(budget) = a.budget.filter(|b| took > *b) {
                eprintln!(
                    "✗ {} kills took {:.1}s; the budget is {}s (seed {})\n  hint: make agentd \
                     start and recover faster; do not raise the budget",
                    a.kills,
                    took.as_secs_f64(),
                    budget.as_secs(),
                    a.seed
                );
                return ExitCode::FAILURE;
            }
            println!(
                "kill harness: {} kills ({} during a compaction) in {} runs ({} compacted, \
                 {} replicated, {} scripts through the gateway, {} calls sent again, {} \
                 subsessions, {} lost to a kill, {} subagents killed); {} procedure kills in {} \
                 runs ({} of the runner, {} of an agent call, {} executes sent again, {} restarts), {:.1}s \
                 (seed {})",
                a.kills,
                done.in_fork,
                done.runs,
                done.compacted,
                done.replicated,
                done.scripts,
                done.resent,
                done.subsessions,
                done.lost,
                done.killed_subagents,
                done.procs.kills,
                done.procs.runs,
                done.procs.runner,
                done.procs.calls,
                done.procs.resent,
                done.procs.restarts,
                took.as_secs_f64(),
                a.seed
            );
            ExitCode::SUCCESS
        }
        Err(f) => {
            eprintln!("✗ kill harness failed after {} kills (seed {}):", f.kills, a.seed);
            for line in format!("{:#}", f.error).lines() {
                eprintln!("  {line}");
            }
            eprintln!("  failpoints of the run, in order: {}", f.failpoints.join(", "));
            if let Some(root) = f.root {
                eprintln!("  the run's files: {}", root.display());
            }
            eprintln!(
                "  hint: repeat with `cargo xtask kill --kills {} --seed {}`",
                a.kills, a.seed
            );
            ExitCode::FAILURE
        }
    }
}

/// What the runs did.
#[derive(Default)]
struct Done {
    runs: u32,
    /// Kills that left a compaction in progress.
    in_fork: u32,
    /// Runs that ended with a compaction completed after fork steps.
    compacted: u32,
    /// Runs that replicated to a fake fleetd: every second one.
    replicated: u32,
    /// `codemode` steps that ended `Ok` through the gateway, in runs that
    /// finished.
    scripts: u32,
    /// Gateway calls sent again after a kill, in runs that finished.
    resent: u32,
    /// Subsessions with their item, in runs that finished.
    subsessions: u32,
    /// Of them, the ones whose item is `lost`.
    lost: u32,
    /// Runs that finished and killed the subagent's agentd.
    killed_subagents: u32,
    /// The procedure runs.
    procs: proc::Done,
}

/// Kills of procedure runs by default (`fleetd/procedures.md`, "Tests").
const PROC_KILLS: u32 = 20;

/// Where each run kills its first `agentd init`, in turn: each commit of
/// init (it has three), before and after it, and once past them all.
const INIT_KILLS: [&str; 7] = [
    "before_commit:1",
    "after_commit:1",
    "before_commit:2",
    "after_commit:2",
    "before_commit:3",
    "after_commit:3",
    "after_commit:4",
];

/// Where each run kills its `agentd subsession` ([`subsession`]), in turn:
/// before and after the commit that makes its log, and once past it.
const SUB_KILLS: [&str; 3] = ["before_commit:1", "after_commit:1", "after_commit:2"];

/// Runs scripted runs until `a.kills` kills.
fn kills(a: &Args) -> Result<Done, Failure> {
    let bins = Bins { agentd: a.bins.join("agentd"), daffy: a.bins.join("daffy") };
    let mut rng = Rng::new(a.seed);
    let mut kills = 0;
    let mut done = Done::default();
    while kills < a.kills {
        done.runs += 1;
        let mut failpoints = Vec::new();
        let fail = |error, kills, failpoints, root| Failure { error, kills, failpoints, root };
        // Every second run replicates (`agentd/replication.md`, "Tests").
        let replicate = done.runs % 2 == 1;
        done.replicated += u32::from(replicate);
        let n = usize::try_from(done.runs).unwrap_or(0);
        let (init_kill, sub_kill) =
            (INIT_KILLS[n % INIT_KILLS.len()], SUB_KILLS[n % SUB_KILLS.len()]);
        let mut run = Run::new(&bins, replicate, init_kill, sub_kill).map_err(|e| {
            fail(e, kills, vec![format!("init {init_kill}, subsession {sub_kill}")], None)
        })?;
        // Offered to each life until a unit took it.
        let (loss, child_kills) = (rng.sub_loss(), rng.child_kills());
        let child = daffy_core::children::subagent::unit(script::CHILD);
        loop {
            let agentd = (kills < a.kills).then(|| rng.failpoint(run.replicates()));
            let sub =
                if run.units.subsession_armed() { rng.sub_failpoint() } else { Some(loss.clone()) };
            let child = match run.units.armed(&child) {
                Some(_) => rng.child_failpoint(),
                None => Some(child_kills.clone()),
            };
            let armed = Armed { agentd, sub, child };
            failpoints.push(armed.to_string());
            let end = run.life(&armed).and_then(|end| Ok((end, run.check(end == End::Finished)?)));
            match end {
                Ok((End::Killed, seen)) => {
                    kills += 1;
                    done.in_fork += u32::from(seen.forks.open);
                }
                Ok((End::Finished, seen)) => {
                    done.compacted += u32::from(seen.forks.completed > 0);
                    done.scripts += seen.scripts;
                    done.resent += seen.resent;
                    done.subsessions += seen.children.subsessions;
                    done.lost += seen.children.lost;
                    done.killed_subagents += u32::from(run.subagent_killed());
                    break;
                }
                Err(e) => return Err(fail(e, kills, failpoints, Some(run.keep()))),
            }
        }
    }
    done.procs = proc::kills(&bins, &mut rng, a.proc_kills).map_err(|f| Failure {
        error: f.error.context("a procedure run"),
        kills,
        failpoints: f.failpoints,
        root: f.root,
    })?;
    if let Some(error) = unmet(&done) {
        return Err(Failure { error, kills, failpoints: Vec::new(), root: None });
    }
    Ok(done)
}

/// The ratchets on what the runs covered: the first one unmet.
fn unmet(done: &Done) -> Option<anyhow::Error> {
    if done.runs > 0 && done.compacted == 0 {
        let error = anyhow::anyhow!(
            "no run completed a compaction with fork steps; hint: the script must cross \
             compaction.compact_at (crates/kill-harness/src/script.rs)"
        );
        return Some(error);
    }
    if done.replicated > 0 && done.scripts == 0 {
        let error = anyhow::anyhow!(
            "no run completed a codemode script through the gateway; hint: the script's \
             codemode steps must reach the fake fleetd (crates/kill-harness/src/script.rs)"
        );
        return Some(error);
    }
    if done.runs > 0 && done.lost == 0 {
        let error = anyhow::anyhow!(
            "no subsession was lost to a kill; hint: the failpoint of each run's first \
             subsession must land (crates/kill-harness/src/rng.rs, sub_loss)"
        );
        return Some(error);
    }
    if done.runs > 0 && done.killed_subagents == 0 {
        let error = anyhow::anyhow!(
            "no run killed the subagent's agentd; hint: its first failpoint must land \
             (crates/kill-harness/src/rng.rs, child_kills)"
        );
        return Some(error);
    }
    None
}
