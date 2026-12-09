//! agentd as built, on one runtime worker (a one-CPU VM): a line that a
//! background task writes to stderr never stops the control socket. The
//! binary once held the stderr lock for its whole life, so the first line of
//! a task off the main thread (an unreachable fleetd) blocked that worker,
//! and with it the socket, for good.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const DEFINITION: &str = "name = \"a\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
                          definition.retry = \"100ms\"\n";

/// Kills the child if the test fails before it ends.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A port on which nothing listens.
#[cfg(test)]
fn closed_port() -> u16 {
    daffy_core::testing::unused_port()
}

/// One request line on the control socket; its answer line.
#[cfg(test)]
fn ask(data: &Path, line: &str) -> String {
    let mut s = UnixStream::connect(data.join("agentd.sock")).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    writeln!(s, "{line}").unwrap();
    let mut answer = String::new();
    BufReader::new(s).read_line(&mut answer).unwrap_or_else(|e| panic!("{line}: no answer: {e}"));
    answer
}

#[test]
fn a_background_tasks_stderr_line_never_stops_the_control_socket() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    std::fs::write(data.join("definition.toml"), DEFINITION).unwrap();
    let init = Command::new(env!("CARGO_BIN_EXE_agentd"))
        .args(["init", "--data"])
        .arg(data)
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    let child = Command::new(env!("CARGO_BIN_EXE_agentd"))
        .arg("--data")
        .arg(data)
        .args(["--fleetd", &format!("http://127.0.0.1:{}", closed_port())])
        .env("TOKIO_WORKER_THREADS", "1")
        .env("NO_PROXY", "*")
        // agentd needs a key to start; no item comes, so no model call.
        .env("OPENROUTER_API_KEY", "test")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut agentd = Running(child);
    let (tx, lines) = mpsc::channel();
    let stderr = agentd.0.stderr.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    // The replication and command tasks each write a line: fleetd is down.
    let (mut replication, mut commands) = (false, false);
    while !(replication && commands) {
        let line = lines.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|e| {
            panic!("no line from the tasks (replication {replication}, commands {commands}): {e}")
        });
        replication |= line.starts_with("replication: ");
        commands |= line.starts_with("agentd: cannot get commands from fleetd: ");
    }
    // The tasks retry, and write more lines, while the socket answers.
    // A pause goes through the writer; no model is called.
    let paused = ask(data, r#"{"op":"pause","reason":"test"}"#);
    assert!(paused.contains(r#""seq":"#), "{paused}");
    for _ in 0..3 {
        let status = ask(data, r#"{"op":"status"}"#);
        assert!(status.contains(r#""agent":"a""#), "{status}");
        std::thread::sleep(Duration::from_millis(300));
    }
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(i32::try_from(agentd.0.id()).unwrap()),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let code = loop {
        if let Some(status) = agentd.0.try_wait().unwrap() {
            break status.code();
        }
        assert!(std::time::Instant::now() < deadline, "agentd did not stop on SIGTERM");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(code, Some(0));
}
