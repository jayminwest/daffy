//! The child of one script, from agentd's side (`core/codemode.md`,
//! "Process"; `agentd/vm.md`): `daffy-tool-exec <agentd> codemode` as the
//! tool user, its JSON lines, and its kill.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::mpsc::{self, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use daffy_core::tools::ToolUser;
use nix::unistd::Pid;

use super::protocol::{self, FromChild, ToChild};

/// The most stderr text of a child that agentd keeps, for the error of a
/// child that failed.
const MAX_STDERR: u64 = 4096;

/// How long a kill waits for the killed child to be reaped before it kills
/// its group again. A child that outlives `SIGKILL` this long is not
/// waited for.
const REAP_WAIT: Duration = Duration::from_secs(5);

/// How agentd starts the child.
#[derive(Debug, Clone)]
pub enum Launch {
    /// `<program> codemode` as `user` (`ToolUser::command`): with a tool
    /// user, `daffy-tool-exec <program> codemode`. `program` is agentd's
    /// own binary.
    Process { user: ToolUser, program: PathBuf },
    /// [`super::serve`] on a thread of this process, as agentd's own user.
    /// Tests only: it has no kill, and it is no sandbox.
    Thread,
}

impl Launch {
    /// The child of this process run as `user`: agentd's own binary (the
    /// one that serves `tool-io`).
    ///
    /// A binary whose path cannot be found runs as `agentd` from `PATH`.
    #[must_use]
    pub fn of(user: ToolUser) -> Self {
        let program = match user {
            ToolUser::Uid { io, .. } => io.to_owned(),
            ToolUser::Agentd => std::env::current_exe().unwrap_or_else(|_| PathBuf::from("agentd")),
        };
        Self::Process { user, program }
    }
}

/// What the child sends, as agentd reads it.
#[derive(Debug)]
pub(crate) enum Heard {
    Line(FromChild),
    /// The child's stdout ended: with the reason when a line was bad.
    End(Option<String>),
}

/// A running child.
pub(crate) struct Child {
    input: Option<Box<dyn Write + Send>>,
    kill: Option<Box<dyn FnOnce() + Send>>,
    stderr: Arc<Mutex<String>>,
    /// Ends once `stderr` holds all there is.
    told: Option<JoinHandle<()>>,
}

impl Child {
    /// Starts the child. Each line it sends reaches `to` as `wrap(Heard)`,
    /// then one [`Heard::End`].
    ///
    /// # Errors
    ///
    /// The process cannot start.
    pub fn start<E: Send + 'static>(
        launch: &Launch,
        to: Sender<E>,
        wrap: fn(Heard) -> E,
    ) -> std::io::Result<Self> {
        let stderr = Arc::new(Mutex::new(String::new()));
        let err = stderr.clone();
        let keep = move |text: String| *err.lock().unwrap_or_else(PoisonError::into_inner) = text;
        let (input, output, kill, told): (Box<dyn Write + Send>, Box<dyn Read + Send>, _, _) =
            match launch {
                Launch::Process { user, program } => {
                    let p = process(*user, program, keep)?;
                    (Box::new(p.input), Box::new(p.output), Some(p.kill), p.told)
                }
                Launch::Thread => {
                    let (child_in, input) = std::io::pipe()?;
                    let (output, child_out) = std::io::pipe()?;
                    let told = std::thread::spawn(move || {
                        let input = Box::new(BufReader::new(child_in));
                        if let Err(e) = super::serve(input, Box::new(child_out)) {
                            keep(e);
                        }
                    });
                    (Box::new(input), Box::new(output), None, Some(told))
                }
            };
        std::thread::spawn(move || listen(BufReader::new(output), &to, wrap));
        Ok(Self { input: Some(input), kill, stderr, told })
    }

    /// Sends one line. A child that is gone is not an error here: its end
    /// arrives as [`Heard::End`].
    pub fn send(&mut self, line: &ToChild) {
        if let Some(input) = self.input.as_mut()
            && protocol::write_line(input, line).is_err()
        {
            self.input = None;
        }
    }

    /// Kills the child (and closes its input). Once only.
    pub fn kill(&mut self) {
        self.input = None;
        if let Some(kill) = self.kill.take() {
            kill();
        }
    }

    /// What the child wrote on stderr, trimmed, once it has ended: call it
    /// after its stdout ended.
    pub fn stderr(&mut self) -> String {
        if let Some(told) = self.told.take() {
            let _ = told.join();
        }
        self.stderr.lock().unwrap_or_else(PoisonError::into_inner).trim().to_owned()
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.kill();
    }
}

/// A child process.
struct Process {
    input: std::process::ChildStdin,
    output: std::process::ChildStdout,
    kill: Box<dyn FnOnce() + Send>,
    told: Option<JoinHandle<()>>,
}

/// `<program> codemode` as `user`, in a process group of its own, with
/// `TZ=UTC`: its local-time getters must not depend on the host, or a
/// replay after a crash would see another timezone. `keep` gets its stderr.
fn process(
    user: ToolUser,
    program: &std::path::Path,
    keep: impl FnOnce(String) + Send + 'static,
) -> std::io::Result<Process> {
    let mut cmd = user.command(&program.to_string_lossy());
    cmd.arg(super::COMMAND)
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = user.spawn(&mut cmd)?;
    let missing = || std::io::Error::other("the child has no pipe");
    let input = child.stdin.take().ok_or_else(missing)?;
    let output = child.stdout.take().ok_or_else(missing)?;
    let told = child.stderr.take().map(|err| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = err.take(MAX_STDERR).read_to_string(&mut text);
            keep(text);
        })
    });
    let group = Pid::from_raw(i32::try_from(child.id()).unwrap_or(i32::MAX));
    // The waiter reaps the child whenever it ends; the kill ends it now,
    // unless it was reaped (its group id may be another's by then).
    let (reaped, waited) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = child.wait();
        let _ = reaped.send(());
    });
    let kill = Box::new(move || {
        if !matches!(waited.try_recv(), Err(TryRecvError::Empty)) {
            return;
        }
        user.kill_group(group);
        // Again once the child is reaped (as `process::wait_or_kill` in
        // the core): on macOS a process it forks while the first kill
        // goes out can miss it, and the reaped child forks no more.
        if waited.recv_timeout(REAP_WAIT).is_ok() {
            user.kill_group(group);
        }
    });
    Ok(Process { input, output, kill, told })
}

/// Reads the child's lines to their end.
fn listen<E>(mut output: impl BufRead, to: &Sender<E>, wrap: fn(Heard) -> E) {
    loop {
        match protocol::read_line::<FromChild>(&mut output) {
            Ok(Some(line)) => {
                if to.send(wrap(Heard::Line(line))).is_err() {
                    return;
                }
            }
            Ok(None) => break,
            Err(e) => {
                let _ = to.send(wrap(Heard::End(Some(e))));
                return;
            }
        }
    }
    let _ = to.send(wrap(Heard::End(None)));
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::Instant;

    use nix::sys::signal::killpg;

    use super::*;

    /// Whether any process of `group` is alive after 2 s. A zombie is not:
    /// `kill` says `EPERM` for it on macOS, and init reaps it on Linux.
    fn group_alive(group: Pid) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while killpg(group, None).is_ok() {
            if Instant::now() > deadline {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn a_kill_ends_a_child_group_that_forks_all_the_time() {
        // Each kill lands while the child forks: on macOS one group in a
        // few kept a `sleep` when the group was killed only once.
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("forker");
        let pid = dir.path().join("forker.pid");
        std::fs::write(&program, "#!/bin/sh\necho $$ > \"$0.pid\"\nwhile :; do sleep 30 & done\n")
            .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        for _ in 0..8 {
            let _ = std::fs::remove_file(&pid);
            let child = process(ToolUser::Agentd, &program, |_| {}).unwrap();
            let group = loop {
                if let Some(id) =
                    std::fs::read_to_string(&pid).ok().and_then(|t| t.trim().parse().ok())
                {
                    break Pid::from_raw(id);
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            std::thread::sleep(Duration::from_millis(50));
            (child.kill)();
            assert!(!group_alive(group), "process group {group} is dead");
        }
    }
}
