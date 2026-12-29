//! A kill of `agentd subsession` while it makes its log (`core/children.md`,
//! "Lost"): each run starts one on a job of its new agent, in a directory
//! the agent's agentd never reads, kills it at a commit, and checks that it
//! left no log or a whole one, which a second start refuses as not
//! resumable. The scripted run's subsessions cover the parent's side.
//! Its stderr goes to [`STDERR`], not agentd's: the refusal it expects is
//! no line of agentd's own (daffy-730f1b).

use std::fs::OpenOptions;
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentd::startup::DB;
use agentd::subsession::Job;
use anyhow::{Context as _, Result, anyhow, bail};
use daffy_core::children::{self, ChildContext, Spawn};
use daffy_core::log::Store;
use daffy_core::{Clock, Seq};
use nix::sys::signal::Signal;

use crate::check::Checker;
use crate::fleet::CALLER;
use crate::run::Bins;

/// The data directory of the subsession, in the run's.
const DIR: &str = "probe";
/// Its stderr, in the run's directory.
const STDERR: &str = "probe.stderr";
/// The responses it runs on, in its directory: a subsession's.
const SCRIPT: &str = "script.json";
/// Its step id: no step of the agent's.
const STEP_ID: Seq = Seq(1_000_000);
/// A start that its failpoint never kills is stopped after this long.
const WAIT: Duration = Duration::from_secs(30);

/// `agentd subsession` on a job of the agent in `root`, killed at
/// `failpoint` (a commit it reaches while it makes its log or after it).
///
/// # Errors
///
/// The job cannot be made, the subsession exits any other way, or it left
/// a log that is not whole, or one that a second start does not refuse.
pub fn kill(bins: &Bins, root: &Path, failpoint: &str) -> Result<()> {
    let dir = root.join(DIR);
    std::fs::create_dir(&dir)?;
    job(root)?.write(&dir)?;
    std::fs::write(dir.join(SCRIPT), crate::script::subsession().to_string())?;
    let killed = start(bins, root, &dir, Some(failpoint))?;
    if killed.signal() != Some(Signal::SIGKILL as i32) {
        bail!("agentd subsession was not killed at {failpoint}: {killed}");
    }
    crate::check::init::sub_none_or_whole(&dir, CALLER)
        .map_err(|e| anyhow!("agentd subsession killed at {failpoint}: {e}"))?;
    if dir.join(DB).exists() {
        let again = start(bins, root, &dir, None)?;
        if again.code() != Some(i32::from(agentd::exit::NOT_FOUND)) {
            bail!(
                "agentd subsession on the log a kill at {failpoint} left exited {again}, not 3 \
                 (not resumable)"
            );
        }
    }
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// The job of a fresh subsession of the agent in `root`, as its start step
/// writes it.
fn job(root: &Path) -> Result<Job> {
    let text = std::fs::read_to_string(root.join(agentd::definition::FILE))?;
    let def = agentd::definition::resolve(&text, &Checker::env(root))
        .map_err(|e| anyhow!(e.join("\n")))?
        .def;
    let clock: Arc<dyn Clock> = Arc::new(daffy_core::SystemClock);
    let store = Store::open(&root.join(DB), clock)?;
    let task = "count the files";
    let context = ChildContext::Fresh;
    let spawn = Spawn {
        parent: CALLER,
        step_id: STEP_ID,
        task,
        context,
        model: &def.model,
        reasoning: None,
    };
    let (seed, _) = children::seed(&store, &def, &spawn, None)?;
    let tools = children::tools_for(&def, None).map_err(|e| anyhow!(e))?;
    Ok(Job {
        parent: CALLER.into(),
        step_id: STEP_ID,
        task: task.into(),
        context,
        definition: text,
        tools,
        worktree: None,
        seed,
        env: String::new(),
    })
}

/// `agentd subsession --data <dir>` with `failpoint` armed, stopped with
/// `SIGKILL` if it runs [`WAIT`]; its stderr goes to [`STDERR`].
fn start(bins: &Bins, root: &Path, dir: &Path, failpoint: Option<&str>) -> Result<ExitStatus> {
    let mut cmd = Command::new(&bins.agentd);
    cmd.args(["subsession", "--data"]).arg(dir).env("HOME", root.join("home"));
    cmd.env_remove(daffy_core::provider::KEY_VAR).env(agentd::SCRIPT_VAR, dir.join(SCRIPT));
    match failpoint {
        Some(f) => cmd.env(daffy_core::failpoint::VAR, f),
        None => cmd.env_remove(daffy_core::failpoint::VAR),
    };
    let stderr = OpenOptions::new().create(true).append(true).open(root.join(STDERR))?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
        .with_context(|| format!("cannot run {}", bins.agentd.display()))?;
    let begun = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if begun.elapsed() > WAIT {
            let _ = child.kill();
            let _ = child.wait();
            bail!("agentd subsession ({failpoint:?}) ran {}s", WAIT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
