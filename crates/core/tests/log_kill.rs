//! core/log.md: given an append in progress, when the test kills the process,
//! then the event is either fully present or absent.
//!
//! The test binary runs itself as the writer child (`DAFFY_LOG_KILL_DB` set).
//! The child appends batches of `BATCH` events in one transaction each and
//! prints `committed` after each commit. The parent kills it after a few
//! commits, while it is in the middle of the next batch.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use daffy_core::FakeClock;
use daffy_core::log::payloads::{AlertCode, AlertRaised};
use daffy_core::log::{EventKind, NewEvent, Store};

const ENV: &str = "DAFFY_LOG_KILL_DB";
const BATCH: usize = 25;

fn batch(n: usize) -> Vec<NewEvent> {
    let text = format!("batch {n} {}", "x".repeat(4_000));
    (0..BATCH)
        .map(|_| {
            NewEvent::new(EventKind::AlertRaised(AlertRaised {
                code: AlertCode::DiskLow,
                text: text.clone(),
            }))
        })
        .collect()
}

/// The child half. A no-op unless the parent set `ENV`.
#[test]
fn writer_child() {
    let Some(path) = std::env::var_os(ENV) else { return };
    let mut store = Store::open(Path::new(&path), Arc::new(FakeClock::default())).unwrap();
    let mut out = std::io::stdout();
    // Runs until the parent kills it, or a write fails when it stops reading.
    for n in 0..usize::MAX {
        store.append_all(batch(n)).unwrap();
        out.write_all(b"committed\n").unwrap();
        out.flush().unwrap();
    }
}

#[test]
fn a_killed_append_is_all_or_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.db");
    drop(Store::create(&path, "pm", Arc::new(FakeClock::default())).unwrap());

    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "writer_child", "--nocapture", "--test-threads=1"])
        .env(ENV, &path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let commits =
        BufReader::new(stdout).lines().map(Result::unwrap).filter(|l| l == "committed").take(5);
    assert_eq!(commits.count(), 5);
    child.kill().unwrap();
    child.wait().unwrap();

    let store = Store::open(&path, Arc::new(FakeClock::default())).unwrap();
    store.check_integrity().unwrap();
    let events = store.read(..).unwrap();
    assert!(events.len() >= 5 * BATCH, "{}", events.len());
    assert_eq!(events.len() % BATCH, 0, "a batch is fully present or absent");
    for (i, chunk) in events.chunks(BATCH).enumerate() {
        let want = batch(i);
        let got: Vec<&EventKind> = chunk.iter().map(|e| &e.kind).collect();
        assert_eq!(got, want.iter().map(|e| &e.kind).collect::<Vec<_>>());
    }
}
