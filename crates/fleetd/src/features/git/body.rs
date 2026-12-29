//! The git proxy's streamed bodies, its journal line and a push's row.
//! Neither body holds more than the chunk in hand (a push's ref updates
//! aside, at most 64 KB): each passes frames on as they come and counts
//! their bytes. The line, and a push's `git_pushed` row, are written when
//! the response body ends or git goes away, whichever is first.

use std::io::Write as _;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::body::{Body, Bytes, HttpBody};
use axum::http::StatusCode;
use daffy_core::fleet::git::{GitPushed, RefUpdate};
use daffy_core::fleet::{Actor, AgentName};
use daffy_core::relay::{Progress, Silence};
use daffy_core::source_chain;
use hyper::body::{Frame, SizeHint};
use tokio::sync::OwnedSemaphorePermit;
use tokio::time::Instant;

use crate::Fleet;

/// A byte count shared by a body and its journal line.
type Counter = Arc<AtomicU64>;

/// One poll of a body's next frame, or the error that ended it.
type Polled = Poll<Option<Result<Frame<Bytes>, axum::Error>>>;

fn bytes(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

/// One request's journal line: `git <head> <status> <bytes up> <bytes
/// down> <ms><tail>`, one write to fd 2 (the journal on the fleet VM).
pub(super) struct Journal {
    /// `<agent> <method> <owner>/<repo> <service>`.
    head: String,
    started: Instant,
    up: Counter,
}

impl Journal {
    pub(super) fn new(head: String, started: Instant) -> Self {
        Self { head, started, up: Arc::default() }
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
        let line = format!("{} {status} {up} {down} {ms}{tail}\n", self.head);
        let _ = std::io::stderr().write_all(line.as_bytes());
    }
}

/// A push on its way to GitHub: its `git_pushed` row once GitHub answered
/// (invariant 5).
pub(super) struct Push {
    fleet: Fleet,
    agent: AgentName,
    repo: String,
    refs: Vec<RefUpdate>,
}

impl Push {
    pub(super) fn new(fleet: &Fleet, agent: &AgentName, repo: &str, refs: Vec<RefUpdate>) -> Self {
        Self { fleet: fleet.clone(), agent: agent.clone(), repo: repo.to_ascii_lowercase(), refs }
    }

    /// Writes the row, by the agent, off the async threads. A failed write
    /// loses the row, never the push.
    pub(super) fn record(self, status: StatusCode) {
        let Self { fleet, agent, repo, refs } = self;
        let name = agent.to_string();
        let row = GitPushed { agent: name.clone(), repo, refs, status: status.as_u16() };
        let write = move || {
            let _ = fleet.write(|db| db.append(&Actor::Agent(agent), Some(name.as_str()), &row));
        };
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => drop(rt.spawn_blocking(write)),
            Err(_) => write(),
        }
    }
}

/// git's request body on its way to GitHub: first the `prefix` read for
/// a push's ref updates, then the rest, at most `cap` bytes in all: the
/// frame that goes over fails the body. Each frame it passes marks `moved`,
/// so the request's [`silent`](daffy_core::relay::silent) bound sees it
/// (daffy-e0659f). reqwest wants a `Sync` body and axum's is not: the mutex
/// makes it one, and is never contended (`poll_frame` has the body by
/// `&mut`).
pub(super) struct Upload {
    prefix: Option<Bytes>,
    body: Mutex<Body>,
    bytes: Counter,
    cap: u64,
    moved: Progress,
}

impl Upload {
    pub(super) fn new(
        prefix: Bytes,
        body: Body,
        bytes: Counter,
        cap: u64,
        moved: Progress,
    ) -> Self {
        let prefix = (!prefix.is_empty()).then_some(prefix);
        Self { prefix, body: Mutex::new(body), bytes, cap, moved }
    }

    fn count(&self, len: usize) -> Result<(), axum::Error> {
        let sent = self.bytes.fetch_add(bytes(len), Ordering::Relaxed);
        if sent.saturating_add(bytes(len)) > self.cap {
            let e = std::io::Error::other(format!("request body over {} bytes", self.cap));
            return Err(axum::Error::new(e));
        }
        Ok(())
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
        if let Some(prefix) = this.prefix.take() {
            this.moved.frame();
            if let Err(e) = this.count(prefix.len()) {
                return Poll::Ready(Some(Err(e)));
            }
            return Poll::Ready(Some(Ok(Frame::data(prefix))));
        }
        let body = this.body.get_mut().unwrap_or_else(PoisonError::into_inner);
        let frame = ready!(Pin::new(body).poll_frame(cx));
        this.moved.frame();
        if let Some(data) = frame.as_ref().and_then(|f| f.as_ref().ok()?.data_ref())
            && let Err(e) = this.count(data.len())
        {
            return Poll::Ready(Some(Err(e)));
        }
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.prefix.is_none()
            && self.body.lock().unwrap_or_else(PoisonError::into_inner).is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        let rest = self.body.lock().unwrap_or_else(PoisonError::into_inner).size_hint();
        let first = self.prefix.as_ref().map_or(0, |p| bytes(p.len()));
        let mut hint = SizeHint::new();
        if let Some(upper) = rest.upper() {
            hint.set_upper(upper.saturating_add(first));
        }
        hint.set_lower(rest.lower().saturating_add(first));
        hint
    }
}

/// GitHub's response body on its way to git. Dropping it (at the end, or
/// when git closes the connection) drops GitHub's request, writes the
/// journal line and a push's row, and frees the agent's slot. A frame that
/// keeps GitHub's answer silent for [`IDLE`](daffy_core::relay::IDLE) ends
/// it (daffy-e0659f).
pub(super) struct Download {
    body: reqwest::Body,
    journal: Journal,
    status: StatusCode,
    bytes: u64,
    /// The hint of a GitHub 401, 403 or 404, then a broken stream's error.
    tail: String,
    /// The stream ended or broke: a drop before that is git going away.
    ended: bool,
    silence: Silence,
    push: Option<Push>,
    _slot: Option<OwnedSemaphorePermit>,
}

impl Download {
    pub(super) fn new(
        body: reqwest::Body,
        journal: Journal,
        status: StatusCode,
        tail: String,
        push: Option<Push>,
        slot: Option<OwnedSemaphorePermit>,
        idle: Duration,
    ) -> Self {
        Self {
            body,
            journal,
            status,
            bytes: 0,
            tail,
            ended: false,
            silence: Silence::new(idle),
            push,
            _slot: slot,
        }
    }

    /// Nothing from GitHub yet: [`IDLE`](daffy_core::relay::IDLE) of that
    /// ends the body (daffy-e0659f).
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
        if let Some(push) = self.push.take() {
            push.record(self.status);
        }
    }
}
