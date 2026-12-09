//! The stop of a kill harness unit (daffy-730f1b): within its waits, and
//! of the process that holds the lock, whatever `pid` named at first.

use std::fs::OpenOptions;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::*;

/// A pid that no process has: above every `pid_max`.
const NO_PROCESS: &str = "2147483646";

/// Starts `script` under `sh` in `unit` as `launch` starts a unit: its
/// process holds the locked [`LOCK`] on its stdin.
fn start(unit: &Path, script: &str) {
    std::fs::create_dir_all(unit).unwrap();
    let mut open = OpenOptions::new();
    let lock = open.create(true).truncate(false).write(true).open(unit.join(LOCK)).unwrap();
    lock.lock().unwrap();
    let mut child = Command::new("/bin/sh")
        .args(["-c", script])
        .current_dir(unit)
        .stdin(Stdio::from(lock))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::spawn(move || child.wait());
}

/// Waits up to 10 s for `unit`'s [`PID`] file to name a process.
fn wait_for_pid(unit: &Path) {
    let start = Instant::now();
    while read_pid(unit).is_none() {
        assert!(start.elapsed() < Duration::from_secs(10), "the unit wrote no pid");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_stop_kills_a_unit_that_ignores_sigterm_within_its_waits() {
    let root = tempfile::tempdir().unwrap();
    let unit = root.path().join("daffy-child@child.service");
    start(&unit, "trap '' TERM; echo $$ > pid.tmp; mv pid.tmp pid; exec sleep 60");
    wait_for_pid(&unit);
    assert!(unit_runs(&unit).unwrap(), "the unit runs");
    let begin = Instant::now();
    let stopped = stop_within(&unit, Duration::from_millis(300), Duration::from_secs(5));
    assert!(stopped.unwrap(), "the SIGKILL ended the unit");
    assert!(!unit_runs(&unit).unwrap(), "its lock is free");
    let took = begin.elapsed();
    assert!(took >= Duration::from_millis(300), "SIGTERM did not end it: {took:?}");
    assert!(took < Duration::from_secs(5), "the stop took {took:?}");
}

#[test]
fn a_stop_reaches_the_unit_when_its_pid_file_named_a_gone_process() {
    // agentd died after the unit's start and before its write of `pid`:
    // the file names a gone process until the unit writes its own.
    let root = tempfile::tempdir().unwrap();
    let unit = root.path().join("daffy-child@child.service");
    std::fs::create_dir_all(&unit).unwrap();
    std::fs::write(unit.join(PID), NO_PROCESS).unwrap();
    start(&unit, "trap '' TERM; sleep 1; echo $$ > pid.tmp; mv pid.tmp pid; exec sleep 60");
    let begin = Instant::now();
    let stopped = stop_within(&unit, Duration::from_millis(100), Duration::from_secs(8));
    assert!(stopped.unwrap(), "the stop found the unit's own pid");
    assert!(!unit_runs(&unit).unwrap(), "its lock is free");
    assert!(begin.elapsed() < Duration::from_secs(8), "the stop took {:?}", begin.elapsed());
}

#[test]
fn a_unit_that_does_not_run_is_stopped_at_once() {
    let root = tempfile::tempdir().unwrap();
    let unit = root.path().join("daffy-child@gone.service");
    assert!(stop_unit(&unit).unwrap(), "no lock file: no unit");
    std::fs::create_dir_all(&unit).unwrap();
    std::fs::write(unit.join(LOCK), "").unwrap();
    std::fs::write(unit.join(PID), NO_PROCESS).unwrap();
    let begin = Instant::now();
    assert!(stop_unit(&unit).unwrap(), "a free lock: no unit");
    assert!(begin.elapsed() < Duration::from_secs(1), "no wait for a unit that is gone");
}

#[test]
fn a_unit_records_its_own_pid_whole() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(PID), "0").unwrap();
    assert!(read_pid(root.path()).is_none(), "pid 0 is no process");
    write_pid(&root.path().join(PID), 4242).unwrap();
    assert_eq!(read_pid(root.path()), Some(Pid::from_raw(4242)));
    let left: Vec<_> = std::fs::read_dir(root.path()).unwrap().flatten().collect();
    assert_eq!(left.len(), 1, "no temp file is left: {left:?}");
}
