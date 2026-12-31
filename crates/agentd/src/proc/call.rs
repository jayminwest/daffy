//! One `agent()` call of a procedure run (`core/procedure.md`,
//! "`agent(opts)`"; `core/harness.md`, "Profiles"): its data directory,
//! its log with the prompt as its first item, the loop to its first
//! `GoIdle` in a process of its own (`agentd proc-call`), and its result.
//!
//! The loop is a subsession's (`crate::subsession`): it ends at its first
//! `GoIdle`, writes its result file, and its log replicates to fleetd under
//! the call's path (`run-<id>/c<n>-<k>`, `run-<id>/e<epoch>-c<n>-<k>` from
//! epoch 2: `RunPath`). Each execution has a directory and a
//! log of its own, never resumed: a lost call runs again whole. Its
//! `tools.workdir` is its own and is removed at its end (K4).

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use daffy_core::Clock;
use daffy_core::children::Outcome;
use daffy_core::children::subagent::PARENT;
use daffy_core::log::Source;
use daffy_core::log::payloads::InboxItem;
use daffy_core::procedure::attribution::RunPath;
use daffy_core::procedure::journal::RunId;
use daffy_core::tools::ToolUser;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::definition::{self, Env};
use crate::exit::{self, Exit};
use crate::init;
use crate::machine_auth::MachineSigner;
use crate::machine_auth::cli::MachineArgs;
use crate::replication::Link;
use crate::startup::DB;
use crate::subsession::{Ending, Prepared, RESULT, atomic};
use crate::{children, stderr};

/// The call file in the data directory: the runner writes it before it
/// starts `agentd proc-call`.
pub const CALL: &str = "call.json";

/// The call's own `tools.workdir`, in its data directory.
const WORK: &str = "work";

/// The call's `state.md`, in a directory of its own that the tool user can
/// write: `state::init` makes the file as that user. Not in `work`, which
/// starts empty, nor beside `agent.db`, which is not the tool user's.
const STATE: &str = "state/state.md";

/// One execution of an agent call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCall {
    pub run: u64,
    /// The run's epoch: a restart's calls have paths of their own.
    pub epoch: u32,
    pub n: u32,
    /// `k`: 1 for its first execution, + 1 for each later one.
    pub tries: u32,
    /// The call definition fleetd built (`procedure::call_definition`).
    pub definition: String,
    pub prompt: String,
}

impl AgentCall {
    /// `run-<id>`: the log's parent, and the script's `x-daffy-agent`.
    #[must_use]
    pub fn parent(&self) -> String {
        format!("run-{}", self.run)
    }

    /// Its log's agent, replica and definition name: `run-<id>/c<n>-<k>`,
    /// or `run-<id>/e<epoch>-c<n>-<k>` from epoch 2.
    #[must_use]
    pub fn path(&self) -> String {
        RunPath::Call { run: RunId(self.run), epoch: self.epoch, n: self.n, k: self.tries }
            .to_string()
    }

    /// Its data directory under `root`: `<root>/<path>`.
    #[must_use]
    pub fn dir(&self, root: &Path) -> PathBuf {
        root.join(self.path())
    }

    /// Writes the call file in `dir`, whole or not at all.
    ///
    /// # Errors
    ///
    /// IO failures.
    pub fn write(&self, dir: &Path) -> std::io::Result<()> {
        fs::create_dir_all(dir)?;
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        atomic(&dir.join(CALL), &bytes)
    }
}

/// Runs agent calls to their end.
pub trait Calls: Send + Sync {
    /// Runs `call` to its end: its result file.
    ///
    /// # Errors
    ///
    /// The call's process ended with no result (a crash): its exit, as text.
    fn run(&self, call: &AgentCall) -> Result<Outcome, String>;

    /// The pass is over: every call still running ends now, and none
    /// starts after. A call that ends so is no crash: nothing reports it.
    fn stop(&self);

    /// Whether [`Calls::stop`] was called.
    fn stopped(&self) -> bool;
}

/// Each call in `agentd proc-call`, a process of its own in a process
/// group of its own, which [`Calls::stop`] kills: the pass ends its calls
/// itself, with or without the unit's cgroup.
#[derive(Debug, Default)]
pub struct Processes {
    /// agentd's own binary.
    pub program: PathBuf,
    /// Arguments before `proc-call`: none for agentd (tests run a script
    /// as `/bin/sh <script>`).
    pub args: Vec<String>,
    /// Where the calls' data directories go.
    pub root: PathBuf,
    pub fleetd: Option<String>,
    pub tool_user: Option<String>,
    /// `tool_user` as this process resolved it: who a call's tools run as.
    pub user: ToolUser,
    /// `--machine-key` and `--machine-name` for each call's agentd.
    pub machine: MachineArgs,
    /// Signs the call's log push when `--machine-key` is set.
    pub signer: Option<MachineSigner>,
    /// The kill harness: the failpoint of the first call this pass starts
    /// (`DAFFY_CALL_FAILPOINT`); no other call inherits the runner's.
    pub failpoint: Mutex<Option<String>>,
    /// The process groups of the running calls; `None` once stopped.
    groups: Mutex<Option<BTreeSet<i32>>>,
}

impl Processes {
    #[must_use]
    pub fn new(program: PathBuf, root: PathBuf) -> Self {
        Self { program, root, groups: Mutex::new(Some(BTreeSet::new())), ..Self::default() }
    }

    fn groups(&self) -> MutexGuard<'_, Option<BTreeSet<i32>>> {
        self.groups.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts `cmd` and keeps its group, unless the pass is over.
    fn start(&self, cmd: &mut Command) -> Result<Child, String> {
        let mut groups = self.groups();
        let Some(running) = groups.as_mut() else { return Err(STOPPED.into()) };
        let child = cmd.spawn().map_err(|e| format!("cannot start agentd proc-call: {e}"))?;
        running.insert(i32::try_from(child.id()).unwrap_or(i32::MAX));
        Ok(child)
    }
}

/// What a call that [`Calls::stop`] ended, or refused to start, gives.
const STOPPED: &str = "the pass is over";

impl Calls for Processes {
    fn run(&self, call: &AgentCall) -> Result<Outcome, String> {
        let dir = call.dir(&self.root);
        call.write(&dir).map_err(|e| format!("cannot write {}: {e}", dir.display()))?;
        // The tool user must reach `work` in it: through the run's directory too.
        for d in dir.ancestors().take_while(|d| *d != self.root) {
            share(d, self.user, 0o710)
                .map_err(|e| format!("cannot open {} to the tool user: {e}", d.display()))?;
        }
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args).arg(COMMAND).arg("--data").arg(&dir);
        if let Some(url) = &self.fleetd {
            cmd.arg("--fleetd").arg(url);
        }
        if let Some(user) = &self.tool_user {
            cmd.arg("--tool-user").arg(user);
        }
        self.machine.apply(&mut cmd);
        cmd.env_remove(daffy_core::failpoint::VAR);
        if let Some(f) = self.failpoint.lock().unwrap_or_else(PoisonError::into_inner).take() {
            cmd.env(daffy_core::failpoint::VAR, f);
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).process_group(0);
        let child = self.start(&mut cmd)?;
        let group = i32::try_from(child.id()).unwrap_or(i32::MAX);
        let out = child.wait_with_output();
        // Reaped: the group id may be another's from now on.
        let stopped = self.groups().as_mut().is_none_or(|g| !g.remove(&group));
        remove_work(self.user, &dir.join(WORK));
        let out = out.map_err(|e| format!("cannot wait for agentd proc-call: {e}"))?;
        if stopped {
            return Err(STOPPED.into());
        }
        if let Some(url) = &self.fleetd
            && let Err(e) = push_log(url, call, &dir, self.signer.as_ref())
        {
            stderr::sink()(&format!("agentd: proc: {e}"));
        }
        read_result(&dir).map_err(|e| {
            let err = String::from_utf8_lossy(&out.stderr);
            let tail: String =
                err.trim().lines().last().unwrap_or_default().chars().take(500).collect();
            format!("{} ({e}): {tail}", out.status)
        })
    }

    fn stop(&self) {
        let Some(running) = self.groups().take() else { return };
        for group in running {
            // Its tools run in groups of their own, as the tool user: the
            // unit's cgroup ends those; this ends the call's loop, so it
            // starts no more and writes no result.
            let _ = killpg(Pid::from_raw(group), Signal::SIGKILL);
        }
    }

    fn stopped(&self) -> bool {
        self.groups().is_none()
    }
}

/// Pushes the tail of the log of `call` in `dir` that fleetd lacks, as
/// `run-<id>/c<n>-<k>`: its process ended, and its replication task with
/// it (`core/children.md`, "Log after the end"). The runner pushes it
/// before it reports the call's end, while its pass is live. A call with
/// no log pushes nothing.
///
/// # Errors
///
/// The log does not read, or fleetd refuses or cannot be reached: the
/// text names the call.
pub fn push_log(
    fleetd: &str,
    call: &AgentCall,
    dir: &Path,
    signer: Option<&MachineSigner>,
) -> Result<(), String> {
    let path = call.path();
    let fail = |e: String| format!("cannot push the log of {path} to fleetd: {e}");
    let Some(log) = children::log_of(dir).map_err(|e| fail(e.to_string()))? else {
        return Ok(());
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| fail(e.to_string()))?;
    rt.block_on(Link::new(fleetd).with_signer(signer.cloned()).drain(&path, &log)).map_err(fail)
}

/// The environment variable that arms the first agent call of a pass in
/// the kill harness build (`daffy_core::failpoint`).
pub const CALL_FAILPOINT_VAR: &str = "DAFFY_CALL_FAILPOINT";

/// The argument that runs one call (`agentd proc-call`).
pub const COMMAND: &str = "proc-call";

/// The result file of the call in `dir`.
///
/// # Errors
///
/// No result file, or one that is not an outcome.
pub fn read_result(dir: &Path) -> Result<Outcome, String> {
    let bytes = fs::read(dir.join(RESULT)).map_err(|e| format!("no result: {e}"))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("a bad result file: {e}"))
}

/// The log of the call of `<data>/call.json`, made whole as a subagent's is
/// ([`init::child`]): the `agent` row of its path with parent `run-<id>`,
/// its definition, the `Init` compaction, and the prompt as its first
/// item. Its definition runs as given, with the path as its name, a
/// `state.md` in a directory of its own and an empty `tools.workdir` of its own.
///
/// # Errors
///
/// Exit 3 when `agent.db` exists (a call is never resumed) or there is no
/// call file; 5 when the call or its definition is not valid; the log's
/// exits.
pub fn create(
    data: &Path,
    fleetd: Option<&str>,
    clock: &Arc<dyn Clock>,
    env: &Env,
) -> Result<Prepared, Exit> {
    let check = "proc-call (call)";
    let db = data.join(DB);
    if db.exists() {
        return Err(Exit::new(
            exit::NOT_FOUND,
            check,
            format!("call {} is not resumable: {} exists", data.display(), db.display()),
            "a lost call runs again whole, with a new log",
        ));
    }
    let path = data.join(CALL);
    let hint = "the runner writes the call file before it starts agentd proc-call";
    let text = fs::read(&path).map_err(|e| {
        Exit::new(exit::NOT_FOUND, check, format!("cannot read {}: {e}", path.display()), hint)
    })?;
    let call: AgentCall = serde_json::from_slice(&text).map_err(|e| {
        Exit::new(exit::INVALID, check, format!("{} is not a call: {e}", path.display()), hint)
    })?;
    let invalid =
        |e: String| Exit::new(exit::INVALID, check, e, "fleetd builds the call definition");
    let mut loaded =
        definition::resolve(&call.definition, env).map_err(|e| invalid(e.join("\n")))?;
    loaded.def.name = call.path();
    // A run VM holds no provider key: its model calls are fleetd's to make.
    if let Some(url) = fleetd {
        loaded.def.provider.base_url = format!("{}/v1", url.trim_end_matches('/'));
    }
    let dirs = |e| {
        Exit::new(exit::ERROR, check, format!("cannot make the workdir: {e}"), "check the disk")
    };
    loaded.def.state.path = data.join(STATE);
    writable(&data.join(STATE).with_file_name(""), env.tool_user).map_err(dirs)?;
    loaded.def.tools.workdir = writable(&data.join(WORK), env.tool_user).map_err(dirs)?;
    let first = InboxItem {
        source: Source::new(PARENT),
        sender: Some(call.parent()),
        sent_at: clock.now(),
        dedupe_key: "prompt".to_owned(),
        body: call.prompt.clone(),
        meta: json!({ "run": call.run, "n": call.n }),
        ambient: false,
    };
    init::child(data, &loaded, clock, env.tool_user, &call.parent(), &first)
        .map_err(|e| Exit::new(exit::ERROR, "proc-call (log)", e, "fix the cause"))?;
    Ok(Prepared { loaded, end: Ending::new(data.join(RESULT)) })
}

/// Makes `dir`, empty, for the tool user to write in.
fn writable(dir: &Path, user: ToolUser) -> std::io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    share(dir, user, 0o770)?;
    Ok(dir.to_owned())
}

/// Gives `dir` the tool user's group and `mode`: 0710 lets the user
/// through it, 0770 lets it write there. agentd holds no capability, so it
/// cannot chown to the user; it owns `dir` and is in the user's group (the
/// unit's `SupplementaryGroups`), so it may give `dir` that group. Nothing
/// for [`ToolUser::Agentd`].
fn share(dir: &Path, user: ToolUser, mode: u32) -> std::io::Result<()> {
    let ToolUser::Uid { gid, .. } = user else { return Ok(()) };
    nix::unistd::chown(dir, None, Some(gid.into()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(mode))
}

/// Removes a call's workdir at its end (K4). What the tool user made in it
/// is the tool user's to remove (`rm` as that user); the directory itself
/// is agentd's.
fn remove_work(user: ToolUser, work: &Path) {
    if let ToolUser::Uid { .. } = user {
        let mut cmd = user.command("rm");
        cmd.arg("-rf").arg("--").arg(work);
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if let Ok(mut child) = user.spawn(&mut cmd) {
            let _ = child.wait();
        }
    }
    let _ = fs::remove_dir_all(work);
}

/// The call's `AgentResult` (`core/procedure.md`):
/// `{text, steps, cost, log}`, the cost in USD as a decimal string.
#[must_use]
pub fn agent_result(text: &str, outcome: &Outcome, log: &str) -> serde_json::Value {
    json!({
        "text": text,
        "steps": outcome.steps,
        "cost": usd(outcome.cost_micros),
        "log": log,
    })
}

/// Micro-USD as a decimal string: `1250000` is `1.25`.
fn usd(micros: u64) -> String {
    let (whole, frac) = (micros / 1_000_000, micros % 1_000_000);
    let frac = format!("{frac:06}");
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() { whole.to_string() } else { format!("{whole}.{frac}") }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn call() -> AgentCall {
        AgentCall {
            run: 1,
            epoch: 1,
            n: 1,
            tries: 1,
            definition: String::new(),
            prompt: String::new(),
        }
    }

    /// `/bin/sh <script>` as the call's program: no first exec of a
    /// just-written file (daffy-9d2b84).
    fn processes(root: &Path, body: &str) -> Processes {
        let script = root.join("call.sh");
        fs::write(&script, body).unwrap();
        let mut p = Processes::new("/bin/sh".into(), root.join("calls"));
        p.args = vec![script.to_string_lossy().into_owned()];
        p
    }

    /// Whether any process of `group` is alive after 10 s (a zombie is not).
    fn group_alive(group: i32) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while killpg(Pid::from_raw(group), None).is_ok() {
            if Instant::now() > deadline {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn stop_kills_the_process_group_of_each_running_call_and_starts_no_more() {
        let root = tempfile::tempdir().unwrap();
        // $3 is the data directory: proc-call --data <dir>.
        let body = "echo $$ > \"$3/pid\"\nsleep 30 &\nsleep 30\n";
        let p = Arc::new(processes(root.path(), body));
        let dir = call().dir(&p.root);
        let running = {
            let p = Arc::clone(&p);
            std::thread::spawn(move || p.run(&call()))
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        let group: i32 = loop {
            if let Some(id) =
                fs::read_to_string(dir.join("pid")).ok().and_then(|t| t.trim().parse().ok())
            {
                break id;
            }
            assert!(Instant::now() < deadline, "the call started");
            std::thread::sleep(Duration::from_millis(5));
        };
        p.stop();
        assert_eq!(running.join().unwrap().unwrap_err(), STOPPED);
        assert!(!group_alive(group), "the call and its background sleep are dead");
        assert!(p.stopped());
        assert_eq!(p.run(&call()).unwrap_err(), STOPPED, "no call starts after the stop");
    }

    #[test]
    fn a_call_that_ends_with_no_result_is_a_crash_with_its_exit() {
        let root = tempfile::tempdir().unwrap();
        let p = processes(root.path(), "echo boom >&2\nexit 3\n");
        let e = p.run(&call()).unwrap_err();
        assert!(e.contains("status: 3") && e.contains("no result") && e.ends_with("boom"), "{e}");
        assert!(!p.stopped());
    }
}
