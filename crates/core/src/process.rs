//! Child processes that the core runs (`bash`, hooks), each in its own
//! process group, so one kill reaches every process it started.

use std::process::{Child, ExitStatus};
use std::sync::mpsc;
use std::time::Duration;

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;

/// Waits at most `timeout` for `child`, which must lead its own process
/// group (`process_group(0)`). Then kills the group with `kill`: on a
/// timeout, and also after the child exits, so no process it started
/// outlives it and holds its pipes open. `None`: the timeout came first.
///
/// The group is killed twice: once, then again after the child is reaped.
/// On macOS a process that the child forks while the first kill goes out
/// can miss it and live on in the group; the reaped child forks no more,
/// so the second kill reaches every such process.
pub(crate) fn wait_or_kill(
    mut child: Child,
    timeout: Duration,
    kill: impl Fn(Pid),
) -> std::io::Result<Option<ExitStatus>> {
    let group = Pid::from_raw(i32::try_from(child.id()).unwrap_or(i32::MAX));
    let (tx, rx) = mpsc::channel();
    let wait = std::thread::spawn(move || {
        let _ = tx.send(child.wait());
    });
    let status = rx.recv_timeout(timeout).ok();
    kill(group);
    let _ = wait.join();
    kill(group);
    status.transpose()
}

/// `SIGKILL` to `group`, as this process: a group of its own uid (a hook's).
pub(crate) fn kill_group(group: Pid) {
    let _ = killpg(group, Signal::SIGKILL);
}

/// Test support: whether any process of group `pgid` is still alive after
/// [`GROUP_GONE_WITHIN`], polling every 10 ms. A zombie is not: `kill` says
/// `EPERM` for it on macOS, and init reaps it on Linux. A dead group returns
/// at once; the long wait only matters under load, when the kernel and init
/// are slow to reap. The processes a test checks must outlive this wait, or
/// a group that was never killed passes by exiting on its own.
#[cfg(test)]
pub(crate) fn group_alive(pgid: i32) -> bool {
    let deadline = std::time::Instant::now() + GROUP_GONE_WITHIN;
    while killpg(Pid::from_raw(pgid), None).is_ok() {
        if std::time::Instant::now() > deadline {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

/// How long [`group_alive`] waits for a killed group to be gone.
#[cfg(test)]
pub(crate) const GROUP_GONE_WITHIN: Duration = Duration::from_secs(10);

#[cfg(test)]
mod tests {
    use std::os::unix::process::CommandExt as _;
    use std::process::Command;

    use super::*;

    #[test]
    fn a_timeout_kills_a_group_that_forks_all_the_time() {
        // Each kill lands while the shell forks: on macOS one in three of
        // these groups kept a `sleep` when the group was killed only once.
        for _ in 0..8 {
            let child = Command::new("/bin/sh")
                .args(["-c", "while :; do sleep 30 & done"])
                .process_group(0)
                .spawn()
                .unwrap();
            let group = i32::try_from(child.id()).unwrap();
            let status = wait_or_kill(child, Duration::from_millis(50), kill_group).unwrap();
            assert!(status.is_none(), "the timeout came first");
            assert!(!group_alive(group), "process group {group} is dead");
        }
    }
}
