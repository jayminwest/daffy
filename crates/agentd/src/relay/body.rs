//! The relay's streamed bodies and its journal line. Neither body holds
//! more than the chunk in hand: each passes frames on as they come and
//! counts their bytes. The line is written when the response body ends or
//! git goes away, whichever is first.

use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::body::{Body, Bytes, HttpBody};
use axum::http::StatusCode;
use daffy_core::hooks::Sink;
use daffy_core::relay::{Progress, Silence};
use daffy_core::source_chain;
use http_body::{Frame, SizeHint};
use tokio::time::Instant;

/// A byte count shared by a body and its journal line.
type Counter = Arc<AtomicU64>;

/// One poll of a body's next frame, or the error that ended it.
type Polled = Poll<Option<Result<Frame<Bytes>, axum::Error>>>;

fn bytes(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

/// One request's journal line: `git-relay <head> <status> <bytes up>
/// <bytes down> <ms><tail>` (`agentd/git.md`, "Relay").
pub(super) struct Journal {
    sink: Sink,
    /// `<method> <owner>/<repo> <service>`.
    head: String,
    started: Instant,
    up: Counter,
}

impl Journal {
    pub(super) fn new(sink: &Sink, head: String, started: Instant) -> Self {
        Self { sink: sink.clone(), head, started, up: Arc::default() }
    }

    /// The count of request body bytes, for the [`Upload`].
    pub(super) fn up(&self) -> Counter {
        self.up.clone()
    }

    /// The request body bytes counted so far.
    pub(super) fn sent(&self) -> u64 {
        self.up.load(Ordering::Relaxed)
    }

    pub(super) fn write(&self, status: StatusCode, down: u64, tail: &str) {
        let up = self.up.load(Ordering::Relaxed);
        let ms = self.started.elapsed().as_millis();
        let status = status.as_u16();
        (self.sink)(&format!("git-relay {} {status} {up} {down} {ms}{tail}", self.head));
    }
}

/// git's request body on its way to the upstream, at most `cap` bytes: the
/// frame that goes over fails the body. Each frame it passes marks `moved`,
/// so the request's [`silent`](daffy_core::relay::silent) bound sees it
/// (daffy-e0659f). reqwest wants a `Sync` body and axum's is not: the mutex
/// makes it one, and is never contended (`poll_frame` has the body by
/// `&mut`).
pub(super) struct Upload {
    body: Mutex<Body>,
    bytes: Counter,
    cap: u64,
    moved: Progress,
}

impl Upload {
    pub(super) fn new(body: Body, bytes: Counter, cap: u64, moved: Progress) -> Self {
        Self { body: Mutex::new(body), bytes, cap, moved }
    }
}

impl HttpBody for Upload {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = self.get_mut();
        let body = this.body.get_mut().unwrap_or_else(PoisonError::into_inner);
        let frame = ready!(Pin::new(body).poll_frame(cx));
        this.moved.frame();
        if let Some(data) = frame.as_ref().and_then(|f| f.as_ref().ok()?.data_ref()) {
            let sent = this.bytes.fetch_add(bytes(data.len()), Ordering::Relaxed);
            if sent.saturating_add(bytes(data.len())) > this.cap {
                let e = std::io::Error::other(format!("request body over {} bytes", this.cap));
                return Poll::Ready(Some(Err(axum::Error::new(e))));
            }
        }
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.body.lock().unwrap_or_else(PoisonError::into_inner).is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.lock().unwrap_or_else(PoisonError::into_inner).size_hint()
    }
}

/// Buffers git's request body up to `cap` bytes for signing: each frame
/// counts into `count` and marks `moved`. `Ok(None)` when the body goes
/// over `cap`; `Err` when the body itself fails.
pub(super) async fn buffer(
    mut body: Body,
    count: &Counter,
    cap: u64,
    moved: &Progress,
) -> Result<Option<Vec<u8>>, axum::Error> {
    let mut out = Vec::new();
    loop {
        let next = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
        let Some(frame) = next else { return Ok(Some(out)) };
        moved.frame();
        let data = frame?.into_data().unwrap_or_default();
        let len = bytes(data.len());
        let sent = count.fetch_add(len, Ordering::Relaxed);
        if sent.saturating_add(len) > cap {
            return Ok(None);
        }
        out.extend_from_slice(&data);
    }
}

/// The upstream's response body on its way to git. Dropping it (at the
/// end, or when git closes the connection) drops the upstream request and
/// writes the journal line. A frame that keeps the upstream silent for
/// [`IDLE`](daffy_core::relay::IDLE) ends it (daffy-e0659f).
pub(super) struct Download {
    body: reqwest::Body,
    journal: Journal,
    status: StatusCode,
    bytes: u64,
    /// The hint of an upstream 403 or 404, then a broken stream's error.
    tail: String,
    /// The stream ended or broke: a drop before that is git going away.
    ended: bool,
    silence: Silence,
}

impl Download {
    pub(super) fn new(
        body: reqwest::Body,
        journal: Journal,
        status: StatusCode,
        tail: String,
        idle: Duration,
    ) -> Self {
        Self { body, journal, status, bytes: 0, tail, ended: false, silence: Silence::new(idle) }
    }

    /// Nothing from the upstream yet: [`IDLE`](daffy_core::relay::IDLE) of
    /// that ends the body (daffy-e0659f).
    fn pending(&mut self, cx: &mut Context<'_>) -> Polled {
        let Some(why) = self.silence.expired(cx) else { return Poll::Pending };
        self.ended = true;
        self.tail.push_str(" error: ");
        self.tail.push_str(&why);
        let e = std::io::Error::new(std::io::ErrorKind::TimedOut, why);
        Poll::Ready(Some(Err(axum::Error::new(e))))
    }
}

impl HttpBody for Download {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.body).poll_frame(cx);
        let Poll::Ready(frame) = polled else { return this.pending(cx) };
        this.silence.moved();
        match &frame {
            Some(Ok(f)) => {
                if let Some(data) = f.data_ref() {
                    this.bytes += bytes(data.len());
                }
            }
            Some(Err(e)) => {
                this.tail.push_str(" error: ");
                this.tail.push_str(&source_chain(e));
            }
            None => {}
        }
        this.ended = !matches!(frame, Some(Ok(_))) || this.body.is_end_stream();
        Poll::Ready(frame.map(|r| r.map_err(axum::Error::new)))
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        if !self.ended {
            self.tail.push_str(" error: git closed the connection");
        }
        self.journal.write(self.status, self.bytes, &self.tail);
    }
}
