//! The CLI driven in-process through `cli::run_with`: real argv in, bytes and
//! an exit code out. `agent` runs the commands against a real agentd socket;
//! this file holds the CLI contract tests and the client's retries against
//! a scripted socket.

mod agent;
mod def;
mod e2e;
mod files;
mod fleet;
mod git;
mod github;
mod machine;
mod proc;
mod replica;
mod tools;

use std::io::{self, BufRead, BufReader, Cursor, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::cli::{Io, run_with};
use crate::client::Options;
use crate::output::{Ctx, color_enabled, exit};

pub(super) struct Run {
    pub code: u8,
    pub out: String,
    pub err: String,
}

pub(super) fn opts() -> Options {
    Options { timeout: Duration::from_secs(10) }
}

/// Runs `daffy <args>` with `stdin`.
pub(super) fn daffy_with(args: &[&str], stdin: &str, opts: Options) -> Run {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let full = std::iter::once("daffy").chain(args.iter().copied());
    let io = Io {
        input: Box::new(Cursor::new(stdin.to_owned())),
        out: &mut out,
        err: &mut err,
        color: false,
    };
    let code = run_with(full, io, opts);
    Run {
        code,
        out: String::from_utf8_lossy(&out).into(),
        err: String::from_utf8_lossy(&err).into(),
    }
}

pub(super) fn daffy(args: &[&str]) -> Run {
    daffy_with(args, "", opts())
}

pub(super) fn json(r: &Run) -> Value {
    serde_json::from_str(&r.out).unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}", r.out))
}

pub(super) fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn no_args_and_help_print_help_and_succeed() {
    for args in [&[][..], &["--help"], &["-h"]] {
        let r = daffy(args);
        assert_eq!(r.code, exit::OK);
        assert!(r.out.contains("Usage:"), "{}", r.out);
        for cmd in ["send", "chat", "pause", "resume", "status", "log", "compact"] {
            assert!(r.out.contains(cmd), "{cmd} not in {}", r.out);
        }
    }
}

#[test]
fn an_unknown_command_close_to_a_real_one_names_it() {
    let r = daffy(&["stauts"]);
    assert_eq!(r.code, exit::USAGE);
    assert!(r.err.starts_with("✗ unrecognized subcommand"), "{}", r.err);
    assert!(r.err.contains("status"), "{}", r.err);
}

#[test]
fn usage_errors_honor_json() {
    let r = daffy(&["--json", "--bogus"]);
    assert_eq!((r.code, json(&r)["code"].as_str()), (exit::USAGE, Some("usage")));
}

#[test]
fn version_is_bare_semver_and_json_has_metadata() {
    for flag in ["-v", "--version"] {
        let r = daffy(&[flag]);
        assert_eq!((r.code, r.out.trim()), (exit::OK, env!("CARGO_PKG_VERSION")));
    }
    let doc = json(&daffy(&["--version", "--json"]));
    assert_eq!(
        (doc["name"].as_str(), doc["version"].as_str()),
        (Some("daffy"), Some(env!("CARGO_PKG_VERSION")))
    );
    assert!(doc["platform"].is_string());
}

#[test]
fn with_agentd_down_status_exits_8_and_the_hint_names_the_socket_and_start_command() {
    let dir = tempfile::tempdir().unwrap();
    let r = daffy(&["status", "--data", path(dir.path())]);
    assert_eq!((r.code, r.out.as_str()), (exit::AGENTD_DOWN, ""));
    assert!(r.err.starts_with("✗ agentd is not running: there is no socket\n  "), "{}", r.err);
    assert!(r.err.contains(&format!("{}/agentd.sock", dir.path().display())), "{}", r.err);
    assert!(r.err.contains(&format!("'agentd --data {}'", dir.path().display())), "{}", r.err);
}

#[test]
fn a_json_failure_is_one_envelope_on_stdout_and_stderr_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let r = daffy(&["--json", "send", "hi", "--data", path(dir.path())]);
    let doc = json(&r);
    assert_eq!(r.code, exit::AGENTD_DOWN);
    assert_eq!((doc["success"].as_bool(), doc["command"].as_str()), (Some(false), Some("send")));
    assert_eq!(doc["code"], "agentd_down");
    assert!(doc["hint"].is_string());
    assert_eq!(r.err, "");
}

/// A socket that runs `script` for each connection it accepts, and keeps
/// every request line it read.
fn scripted(
    dir: &Path,
    script: impl Fn(usize, UnixStream) + Send + 'static,
) -> Arc<Mutex<Vec<Value>>> {
    let listener = UnixListener::bind(dir.join("agentd.sock")).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    thread::spawn(move || {
        for (n, conn) in listener.incoming().enumerate() {
            let Ok(conn) = conn else { return };
            let mut line = String::new();
            BufReader::new(&conn).read_line(&mut line).unwrap();
            log.lock().unwrap().push(serde_json::from_str(&line).unwrap());
            script(n, conn);
        }
    });
    seen
}

#[test]
fn a_send_that_loses_its_connection_goes_again_with_the_same_id() {
    let dir = tempfile::tempdir().unwrap();
    let seen = scripted(dir.path(), |n, mut conn| {
        if n > 0 {
            writeln!(conn, "{{\"seq\":7}}").unwrap();
        }
    });
    let r = daffy(&["--json", "send", "hello", "world", "--data", path(dir.path())]);
    assert_eq!((r.code, json(&r)["seq"].as_u64()), (exit::OK, Some(7)));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], seen[1]);
    assert_eq!(
        (seen[0]["op"].as_str(), seen[0]["text"].as_str()),
        (Some("send"), Some("hello world"))
    );
    assert_eq!(seen[0]["id"].as_str().unwrap().len(), 36);
}

#[test]
fn a_send_with_no_answer_tries_4_times_then_exits_8() {
    let dir = tempfile::tempdir().unwrap();
    let held = Arc::new(Mutex::new(Vec::new()));
    let keep = held.clone();
    // Holds each connection open and never answers.
    let seen = scripted(dir.path(), move |_, conn| keep.lock().unwrap().push(conn));
    let fast = Options { timeout: Duration::from_millis(20) };
    let r = daffy_with(&["send", "hi", "--data", path(dir.path())], "", fast);
    assert_eq!(r.code, exit::AGENTD_DOWN);
    // The client wrote all 4 lines before it gave up, but the socket's
    // thread may not have read the last one yet under load: wait for it.
    // No 5th comes, so a count that settles at 4 is exact.
    let deadline = Instant::now() + Duration::from_secs(10);
    while seen.lock().unwrap().len() < 4 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(seen.lock().unwrap().len(), 4);
}

#[test]
fn other_ops_are_sent_once() {
    let dir = tempfile::tempdir().unwrap();
    let seen = scripted(dir.path(), |_, _| {});
    let r = daffy(&["pause", "--data", path(dir.path())]);
    assert_eq!(r.code, exit::AGENTD_DOWN);
    assert!(r.err.contains("closed the connection"), "{}", r.err);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["reason"], "no reason given");
}

#[test]
fn an_error_answer_maps_its_code_to_the_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    scripted(dir.path(), |_, mut conn| {
        writeln!(conn, "{{\"error\":\"bad\",\"code\":\"invalid\",\"hint\":\"fix it\"}}").unwrap();
    });
    let r = daffy(&["resume", "--data", path(dir.path())]);
    assert_eq!((r.code, r.err.as_str()), (exit::INVALID, "✗ bad\n  fix it\n"));
}

/// A socket that answers `line` and closes without reading a request, as
/// agentd does to a peer that is not the operator. It counts its
/// connections, so a test can tell a refusal from a retry.
fn refusing(dir: &Path, line: &'static str) -> Arc<Mutex<usize>> {
    let listener = UnixListener::bind(dir.join("agentd.sock")).unwrap();
    let seen = Arc::new(Mutex::new(0));
    let count = seen.clone();
    thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { return };
            // Counted before the answer, so a client that read the line has
            // already made this connection.
            *count.lock().unwrap() += 1;
            // agentd answers first: this client's write may fail, and the
            // line is still the answer.
            let _ = writeln!(conn, "{line}");
        }
    });
    seen
}

/// agentd's one line to a peer that is not the operator: the CLI says so
/// and exits 1, instead of `agentd_down` (exit 8).
const NOT_OPERATOR: &str = concat!(
    r#"{"error":"uid 4242 is not the operator; agentd answers only exedev","#,
    r#""code":"not_operator","hint":"run daffy as exedev, without sudo"}"#
);

#[test]
fn a_peer_that_is_not_the_operator_gets_not_operator_and_exit_1() {
    let dir = tempfile::tempdir().unwrap();
    let seen = refusing(dir.path(), NOT_OPERATOR);
    let r = daffy(&["status", "--data", path(dir.path())]);
    assert_eq!(r.code, exit::ERROR, "{}", r.err);
    assert!(r.err.starts_with("✗ uid 4242 is not the operator; "), "{}", r.err);
    assert!(r.err.contains("agentd answers only "), "{}", r.err);
    assert!(r.err.trim_end().ends_with(", without sudo"), "{}", r.err);
    assert_eq!(*seen.lock().unwrap(), 1, "a refusal is not retried");
    let doc = json(&daffy(&["--json", "status", "--data", path(dir.path())]));
    assert_eq!(
        (doc["code"].as_str(), doc["success"].as_bool()),
        (Some("not_operator"), Some(false))
    );
    // `daffy log --json` reads through `follow`: the same answer.
    let r = daffy(&["--json", "log", "--data", path(dir.path())]);
    assert_eq!((r.code, json(&r)["code"].as_str()), (exit::ERROR, Some("not_operator")));
}

#[test]
fn color_follows_no_color_then_force_color_then_tty() {
    assert!(!color_enabled(true, Some("1"), true));
    assert!(color_enabled(false, Some("1"), false));
    assert!(!color_enabled(false, Some("0"), true));
    assert!(color_enabled(false, None, true));
    assert!(!color_enabled(false, None, false));
}

#[test]
fn info_is_silenced_by_quiet_and_json() {
    for (quiet, json, expected) in
        [(false, false, "working\n"), (true, false, ""), (false, true, "")]
    {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut ctx = Ctx::new(&mut out, &mut err, json, false);
        ctx.quiet = quiet;
        ctx.info("working").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(String::from_utf8_lossy(&err), expected);
    }
}

/// A stdout that takes `left` bytes, then fails as a closed pipe.
pub(super) struct Pipe {
    pub left: usize,
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        let n = buf.len().min(self.left);
        self.left -= n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
