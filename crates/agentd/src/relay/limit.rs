//! The relay's bounds on what uid `agent` can hold open (`agentd/git.md`,
//! "Relay"): at most [`super::CONNECTIONS`] connections at once, and each
//! one closed once it has waited [`super::IDLE`] with no byte either way.
//! A connection over the limit waits in the kernel's backlog until another
//! one closes.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, Sleep};

/// A listener that takes a connection only with a permit, which the
/// connection holds until it closes.
pub(super) struct Limited {
    tcp: TcpListener,
    permits: Arc<Semaphore>,
    idle: Duration,
}

impl Limited {
    pub(super) fn new(tcp: TcpListener, connections: usize, idle: Duration) -> Self {
        Self { tcp, permits: Arc::new(Semaphore::new(connections)), idle }
    }
}

impl axum::serve::Listener for Limited {
    type Io = Idle<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let Ok(permit) = self.permits.clone().acquire_owned().await else {
            // The semaphore is never closed.
            return std::future::pending().await;
        };
        let (tcp, addr) = axum::serve::Listener::accept(&mut self.tcp).await;
        (Idle::new(tcp, self.idle, permit), addr)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

/// A connection whose read or write fails with `TimedOut` once it has
/// waited `idle` with no read or write done.
pub(super) struct Idle<T> {
    io: T,
    limit: Duration,
    deadline: Pin<Box<Sleep>>,
    /// An operation has been pending since `deadline` was set.
    waiting: bool,
    /// The listener's permit, given back when the connection is dropped.
    _permit: OwnedSemaphorePermit,
}

impl<T: Unpin> Idle<T> {
    pub(super) fn new(io: T, idle: Duration, permit: OwnedSemaphorePermit) -> Self {
        let deadline = Box::pin(tokio::time::sleep(idle));
        Self { io, limit: idle, deadline, waiting: false, _permit: permit }
    }

    /// `op` on the connection, or `TimedOut` once operations have been
    /// pending for `idle` with none done.
    fn bounded<R>(
        &mut self,
        cx: &mut Context<'_>,
        op: impl FnOnce(Pin<&mut T>, &mut Context<'_>) -> Poll<io::Result<R>>,
    ) -> Poll<io::Result<R>> {
        if let Poll::Ready(done) = op(Pin::new(&mut self.io), cx) {
            self.waiting = false;
            return Poll::Ready(done);
        }
        if !self.waiting {
            self.waiting = true;
            self.deadline.as_mut().reset(Instant::now() + self.limit);
        }
        match self.deadline.as_mut().poll(cx) {
            Poll::Ready(()) => {
                let idle = self.limit;
                let e = format!("daffy git relay: no byte either way for {idle:?}");
                Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut, e)))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Idle<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.get_mut().bounded(cx, |io, cx| io.poll_read(cx, buf))
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Idle<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.get_mut().bounded(cx, |io, cx| io.poll_write(cx, buf))
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.get_mut().bounded(cx, |io, cx| io.poll_write_vectored(cx, bufs))
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().bounded(cx, AsyncWrite::poll_flush)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().bounded(cx, AsyncWrite::poll_shutdown)
    }
}
