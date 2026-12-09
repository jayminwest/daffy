//! A gate that check-all starts ahead of its turn (`CONCURRENT`). It runs in
//! its own process group, so ending it ends what it started too (nix and its
//! builders), not only its xtask:
//!
//! - `--bail` stops it ([`Ahead::stop`]): SIGTERM to the group (nix then
//!   stops its builds), SIGKILL to what is left after [`GRACE`].
//! - A Ctrl-C reaches only check-all's own group. The gate holds check-all's
//!   end of a pipe on its stdin and, when that closes ([`watch`]), ends its
//!   group the same way.

use std::io::Read;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::Outcome;

/// Set in a gate started ahead: it leads its process group and watches stdin.
const ENV: &str = "DAFFY_XTASK_AHEAD";
/// How long a stopped gate's group has between SIGTERM and SIGKILL.
const GRACE: Duration = Duration::from_secs(2);

/// A gate running ahead of its turn, its stdout and stderr in one pipe.
pub struct Ahead {
    pub gate: &'static str,
    child: Child,
    /// The output and the instant it ended, when the gate exited.
    output: JoinHandle<(Vec<u8>, Instant)>,
    start: Instant,
    /// Open while check-all wants the gate; [`watch`] reads its end.
    _stdin: Option<ChildStdin>,
}

impl Ahead {
    pub fn start(gate: &'static str, mut cmd: Command) -> std::io::Result<Self> {
        use std::os::unix::process::CommandExt as _;
        let (mut reader, writer) = std::io::pipe()?;
        cmd.stdin(Stdio::piped()).stdout(writer.try_clone()?).stderr(writer);
        cmd.process_group(0).env(ENV, "1");
        let start = Instant::now();
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take();
        // Close this process's write ends, so the reader ends when the gate does.
        drop(cmd);
        let output = std::thread::spawn(move || {
            let mut out = Vec::new();
            // A read error only shortens the output; the exit status decides.
            let _ = reader.read_to_end(&mut out);
            (out, Instant::now())
        });
        Ok(Self { gate, child, output, start, _stdin: stdin })
    }

    /// Waits for the gate: its outcome and its own run time.
    pub fn finish(mut self) -> (Outcome, Duration) {
        let status = self.child.wait();
        let (out, end) = self.output.join().unwrap_or_else(|_| (Vec::new(), Instant::now()));
        let outcome = match status {
            Ok(s) => Outcome {
                gate: self.gate,
                ok: s.success(),
                output: String::from_utf8_lossy(&out).into_owned(),
            },
            Err(e) => Outcome {
                gate: self.gate,
                ok: false,
                output: format!("error: cannot wait for gate: {e}"),
            },
        };
        (outcome, end.duration_since(self.start))
    }

    /// Ends a gate whose result is no longer wanted (`--bail`), with all it started.
    pub fn stop(mut self) {
        self.end();
    }

    fn end(&mut self) {
        let group = self.child.id();
        signal(group, "TERM");
        let until = Instant::now() + GRACE;
        let pause = || std::thread::sleep(Duration::from_millis(20));
        // The leader first: reaped, it no longer counts as alive in the group.
        while Instant::now() < until && matches!(self.child.try_wait(), Ok(None)) {
            pause();
        }
        while Instant::now() < until && signal(group, "0") {
            pause();
        }
        signal(group, "KILL");
        let _ = self.child.wait();
    }
}

/// Sends `sig` (a name, or `0` to test) to process group `group`; true if
/// it reached a process. The shell's `kill` takes a group; std has none.
fn signal(group: u32, sig: &str) -> bool {
    Command::new("sh")
        .args(["-c", r#"kill -s "$1" -- "-$2""#, "sh", sig, &group.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// In a gate started by [`Ahead`]: when check-all lets go of its stdin
/// (it exited, was interrupted or stopped this gate), end this gate's group
/// as [`Ahead::stop`] does. The shell ignores SIGTERM, so it is left to
/// send SIGKILL after [`GRACE`]. Elsewhere a no-op.
pub fn watch() {
    if std::env::var_os(ENV).is_none() {
        return;
    }
    std::thread::spawn(|| {
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        let script = format!(
            r#"trap '' TERM; kill -s TERM -- "-$1"; sleep {}; kill -s KILL -- "-$1""#,
            GRACE.as_secs()
        );
        let _ = Command::new("sh")
            .args(["-c", &script, "sh", &std::process::id().to_string()])
            .stdin(Stdio::null())
            .spawn();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        cmd
    }

    #[test]
    fn a_gate_ahead_keeps_its_output_status_and_own_time() {
        let ahead = Ahead::start("g", sh("echo out; echo err >&2; sleep 0.2; exit 3")).unwrap();
        std::thread::sleep(Duration::from_millis(600));
        let (outcome, took) = ahead.finish();
        assert!(!outcome.ok);
        assert!(
            outcome.output.contains("out") && outcome.output.contains("err"),
            "{}",
            outcome.output
        );
        assert!(took >= Duration::from_millis(200), "{took:?}");
        assert!(
            took < Duration::from_millis(600),
            "the wait for its turn is not its time: {took:?}"
        );
    }

    #[test]
    fn a_gate_ahead_passes_on_exit_zero() {
        let (outcome, _) = Ahead::start("g", sh("true")).unwrap().finish();
        assert!(outcome.ok, "{}", outcome.output);
    }

    /// Ends the gate; true once every process holding its output pipe
    /// (the gate's children included) is gone, within `limit`.
    fn ends_all(script: &str, limit: Duration) -> bool {
        let mut ahead = Ahead::start("g", sh(script)).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let t = Instant::now();
        ahead.end();
        while !ahead.output.is_finished() && t.elapsed() < limit {
            std::thread::sleep(Duration::from_millis(20));
        }
        ahead.output.is_finished()
    }

    #[test]
    fn stopping_a_gate_ahead_ends_its_children_without_the_grace() {
        assert!(ends_all("sleep 30 & sleep 30 & wait", GRACE), "a child outlived the gate");
    }

    #[test]
    fn stopping_a_gate_ahead_kills_children_that_ignore_sigterm() {
        assert!(ends_all("trap '' TERM; sleep 30 & wait", GRACE * 3), "a child outlived the gate");
    }
}
