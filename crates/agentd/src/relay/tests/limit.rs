//! The relay's bounds (`agentd/git.md`, "Relay"): the connection limit, the
//! idle timeout and the cap on a request body.

use std::time::Duration;

use axum::Router;
use axum::extract::Request;
use axum::http::StatusCode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::{Fake, raw, relay_with};

/// A request the relay answers itself (`403`), then closes.
const REFUSED_GET: &str = "GET /api/v3/user HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";

/// A connection to `relay` (`http://<addr>`).
async fn connect(relay: &str) -> TcpStream {
    TcpStream::connect(relay.strip_prefix("http://").unwrap()).await.unwrap()
}

/// The whole answer on `tcp`, if the relay closes it within `wait`.
async fn answered(tcp: &mut TcpStream, wait: Duration) -> Option<String> {
    let mut answer = Vec::new();
    tokio::time::timeout(wait, tcp.read_to_end(&mut answer)).await.ok()?.unwrap();
    Some(String::from_utf8(answer).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_over_the_limit_waits_until_one_closes() {
    let fake = Fake::default();
    let (relay, _) = relay_with(&fake.serve().await, |r| r.connections = 2).await;
    let first = connect(&relay).await;
    let _second = connect(&relay).await;
    let mut third = connect(&relay).await;
    third.write_all(REFUSED_GET.as_bytes()).await.unwrap();
    let early = answered(&mut third, Duration::from_millis(500)).await;
    assert!(early.is_none(), "a third connection was served with two open: {early:?}");
    drop(first);
    let late = answered(&mut third, Duration::from_secs(10)).await.unwrap_or_default();
    assert!(late.starts_with("HTTP/1.1 403 "), "{late:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_connection_is_closed_and_gives_its_place_back() {
    let fake = Fake::default();
    let (relay, _) = relay_with(&fake.serve().await, |r| {
        r.connections = 1;
        r.idle = Duration::from_millis(200);
    })
    .await;
    let mut idle = connect(&relay).await;
    let mut next = connect(&relay).await;
    next.write_all(REFUSED_GET.as_bytes()).await.unwrap();
    let mut rest = Vec::new();
    let closed = tokio::time::timeout(Duration::from_secs(10), idle.read_to_end(&mut rest)).await;
    assert!(closed.is_ok(), "a connection with no byte either way stayed open");
    let answer = answered(&mut next, Duration::from_secs(10)).await.unwrap_or_default();
    assert!(answer.starts_with("HTTP/1.1 403 "), "{answer:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_body_over_the_cap_gets_413_declared_or_sent() {
    // An upstream that reads the body to its end or its error.
    let app = Router::new().fallback(|req: Request| async move {
        let _ = axum::body::to_bytes(req.into_body(), usize::MAX).await;
        StatusCode::OK
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let (relay, lines) = relay_with(&upstream, |r| r.upload = 1000).await;
    let post = "POST /o/r.git/git-receive-pack HTTP/1.1\r\nHost: x\r\nConnection: close\r\n";
    let declared = format!("{post}Content-Length: 1001\r\n\r\n{}", "x".repeat(1001));
    let chunk = "y".repeat(600);
    let body = format!("258\r\n{chunk}\r\n258\r\n{chunk}\r\n0\r\n\r\n");
    let sent = format!("{post}Transfer-Encoding: chunked\r\n\r\n{body}");
    let want = "\r\n\r\ndaffy git relay: a request body is at most 1000 bytes\n";
    for request in [declared, sent] {
        let answer = raw(&relay, &request).await;
        assert!(answer.starts_with("HTTP/1.1 413 "), "{answer}");
        assert!(answer.ends_with(want), "{answer}");
    }
    let lines = lines.lock().unwrap().clone();
    let [declared, sent] = lines.as_slice() else { panic!("{lines:?}") };
    let tail = " error: body over 1000 bytes";
    assert!(declared.starts_with("git-relay POST o/r git-receive-pack 413 0 0 "), "{declared}");
    assert!(sent.starts_with("git-relay POST o/r git-receive-pack 413 "), "{sent}");
    let up: u64 = sent.split(' ').nth(5).unwrap().parse().unwrap();
    assert!(up > 1000, "the upload stopped before the cap: {sent}");
    assert!(declared.ends_with(tail) && sent.ends_with(tail), "{lines:?}");
}
