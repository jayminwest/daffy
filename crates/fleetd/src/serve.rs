//! The HTTP ports' accept loop with a drain (`fleetd/supervision.md`,
//! "Stop"): once [`Fleet::stopping`] resolves, a port takes no new
//! connection, an idle connection closes, and each request in flight may
//! finish within [`crate::Settings::drain`]; a connection still open then
//! is cut. A long-poll or a live stream ends on the same signal, so it
//! does not hold the drain. [`serve`] returns only when every connection
//! of its port is gone, so nothing outlives [`crate::Fleetd::stop`].

use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use hyper::Request;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::{Service as _, service_fn};
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

use crate::Fleet;
use crate::http::Peer;

/// The wait after an accept error (out of file descriptors, say) before the
/// next accept.
const ACCEPT_RETRY: Duration = Duration::from_millis(50);

/// Serves `app` on `listener` until the stop of `fleet`, then drains for
/// at most its `drain`. The service is built once per port; a connection
/// clones it (an `Arc`) and adds only its peer address.
pub(crate) async fn serve(listener: TcpListener, app: Router, fleet: Fleet) {
    let app = TowerToHyperService::new(app);
    let mut conns = JoinSet::new();
    let stopping = fleet.stopping();
    tokio::pin!(stopping);
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((io, peer)) => {
                    conns.spawn(connection(io, app.clone(), peer, fleet.stopping()));
                }
                Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
            },
            () = stopping.as_mut() => break,
        }
        while conns.try_join_next().is_some() {}
    }
    drop(listener);
    let all = async { while conns.join_next().await.is_some() {} };
    let _ = tokio::time::timeout(fleet.settings().drain, all).await;
    conns.shutdown().await;
}

/// One connection from `peer`: served until it closes, or until the drain,
/// then until its request in flight is answered.
async fn connection(
    io: TcpStream,
    app: TowerToHyperService<Router>,
    peer: SocketAddr,
    stopping: impl Future<Output = ()>,
) {
    // The peer address, for the edge check's journal line (`edge::check`):
    // a request extension, not a layer per connection (daffy-435929).
    let service = service_fn(move |mut req: Request<Incoming>| {
        req.extensions_mut().insert(Peer(peer));
        app.call(req)
    });
    let conn = http1::Builder::new().serve_connection(TokioIo::new(io), service);
    tokio::pin!(conn);
    tokio::select! {
        _ = conn.as_mut() => return,
        () = stopping => conn.as_mut().graceful_shutdown(),
    }
    let _ = conn.await;
}
