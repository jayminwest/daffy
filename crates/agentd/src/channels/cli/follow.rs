//! `follow`: stream events with `seq > since` from the socket's own
//! read-only connection, then each new commit (invariant 4).
//!
//! A reader fills a buffer of `channels.cli.follow_buffer` lines and a
//! pump writes them to the client. The reader reads only as many events as
//! the buffer has room for. When the buffer is still full one wake later
//! and newer events wait, the client is slow: it is dropped, and it
//! reconnects with `since` = its last seq. Nothing is lost, and no step
//! waits for a client. A drop can cut the last line; a client keeps only
//! lines that end in a newline. A stream with `wait: false` is never
//! dropped: its end (the connection closes) means every event was sent.

use std::ops::Bound;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use daffy_core::Seq;
use daffy_core::control::{WireEvent, check_kinds};
use daffy_core::log::{LogError, Store};
use rusqlite::OptionalExtension;
use tokio::io::{AsyncWriteExt, BufReader, Lines};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::server::{Shared, error, reply};

/// Most events read at once.
const PAGE: usize = 512;

/// A `follow` request.
pub(super) struct Follow {
    pub since: Seq,
    pub kinds: Option<Vec<String>>,
    pub wait: bool,
}

/// Aborts the task when dropped.
struct Pump(JoinHandle<()>);

impl Drop for Pump {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn pump(mut write: OwnedWriteHalf, mut rx: mpsc::Receiver<String>) {
    while let Some(line) = rx.recv().await {
        if write.write_all(line.as_bytes()).await.is_err() {
            return;
        }
    }
    let _ = write.shutdown().await;
}

/// What one read gave.
enum Read {
    /// Events were read; more may be there.
    More,
    /// Every committed event is read.
    AtEnd,
    /// The buffer is full and newer events wait.
    Full,
}

pub(super) async fn run(
    mut write: OwnedWriteHalf,
    mut lines: Lines<BufReader<OwnedReadHalf>>,
    req: Follow,
    sh: &Arc<Shared>,
) {
    if let Some(kinds) = &req.kinds
        && let Err(e) = check_kinds(kinds)
    {
        let _ = reply(&mut write, &error(&e)).await;
        return;
    }
    let store = match sh.reader() {
        Ok(s) => s,
        Err(e) => {
            let _ = reply(&mut write, &error(&e)).await;
            return;
        }
    };
    let (tx, rx) = mpsc::channel(sh.settings().follow_buffer);
    let mut pumping = Pump(tokio::spawn(pump(write, rx)));
    let mut last = req.since;
    let mut full = false;
    loop {
        let Ok(read) = read(&store, &tx, &mut last, req.kinds.as_deref()) else { return };
        match read {
            Read::More => {
                full = false;
                tokio::task::yield_now().await;
                continue;
            }
            // A stream that ends by itself is never dropped: it only waits.
            Read::Full if full && req.wait => {
                sh.dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Read::Full => full = true,
            Read::AtEnd if !req.wait => {
                drop(tx);
                let _ = (&mut pumping.0).await;
                return;
            }
            Read::AtEnd => full = false,
        }
        let commits = sh.commits.notified();
        tokio::select! {
            () = commits => {}
            () = tokio::time::sleep(sh.poll) => {}
            line = lines.next_line() => if !matches!(line, Ok(Some(_))) { return },
            _ = &mut pumping.0 => return,
        }
    }
}

/// Reads the events after `last` that fit in the buffer and queues the
/// ones of `kinds`.
///
/// The newest seq is read before the page: every seq up to it is
/// committed (one writer commits in seq order), so the page holds each of
/// them that exists. Read after the page, a commit between the two reads
/// would look like a gap and its events would be skipped.
fn read(
    store: &Store,
    tx: &mpsc::Sender<String>,
    last: &mut Seq,
    kinds: Option<&[String]>,
) -> Result<Read, LogError> {
    let max = max_seq(store)?;
    let room = tx.capacity().min(PAGE);
    if room == 0 {
        return Ok(if max > *last { Read::Full } else { Read::AtEnd });
    }
    let hi = Seq(last.get().saturating_add(u64::try_from(room).unwrap_or(u64::MAX)));
    let events = store.read((Bound::Excluded(*last), Bound::Included(hi.min(max))))?;
    for e in &events {
        if kinds.is_none_or(|k| k.iter().any(|k| k == e.kind.name())) {
            let mut line = serde_json::to_string(&WireEvent::of(e)).unwrap_or_default();
            line.push('\n');
            if tx.try_send(line).is_err() {
                return Ok(Read::Full);
            }
        }
        *last = e.seq;
    }
    if max > *last {
        // Every seq up to `hi` is final once a later one exists: skip a gap.
        if max > hi {
            *last = (*last).max(hi);
        }
        return Ok(Read::More);
    }
    Ok(Read::AtEnd)
}

fn max_seq(store: &Store) -> Result<Seq, LogError> {
    let max: Option<i64> =
        store.db().query_row("SELECT MAX(seq) FROM events", [], |r| r.get(0)).optional()?.flatten();
    Ok(Seq(max.and_then(|m| u64::try_from(m).ok()).unwrap_or(0)))
}
