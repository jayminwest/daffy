//! Tests of [`super`] (`agentd/git.md`, "Relay"), in process: the relay in
//! front of a fake upstream that records what reaches it, and in front of
//! `git http-backend` (`backend.rs`) for a real clone, fetch and push; the
//! bounds on connections and bodies in `limit.rs`.

mod backend;
mod limit;
mod prefix;
mod signed;

use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use daffy_core::hooks::Sink;
use http_body::Frame;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};

use super::{REFUSED, Relay, serve};

/// The agent the hint names.
const AGENT: &str = "daffy-pm";

/// The journal lines a relay wrote.
type Lines = Arc<Mutex<Vec<String>>>;

/// A relay to `upstream` on a free loopback port, and its journal.
async fn relay(upstream: &str) -> (String, Lines) {
    relay_with(upstream, |_| {}).await
}

/// [`relay`], with its bounds changed by `bounds` first.
async fn relay_with(upstream: &str, bounds: impl FnOnce(&mut Relay)) -> (String, Lines) {
    let lines = Lines::default();
    let sink: Sink = {
        let lines = lines.clone();
        Arc::new(move |line: &str| lines.lock().unwrap().push(line.to_owned()))
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut relay = Relay::new(upstream, AGENT, sink).unwrap();
    bounds(&mut relay);
    tokio::spawn(serve(listener, relay));
    (format!("http://{addr}"), lines)
}

/// The first journal line that starts with `git-relay <head>`, once written.
async fn line(lines: &Lines, head: &str) -> String {
    let head = format!("git-relay {head} ");
    for _ in 0..500 {
        if let Some(l) = lines.lock().unwrap().iter().find(|l| l.starts_with(&head)) {
            return l.clone();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no journal line {head:?} in {:?}", lines.lock().unwrap());
}

/// What reached the fake upstream.
#[derive(Debug)]
struct Seen {
    method: String,
    uri: String,
    headers: HeaderMap,
}

/// An upstream that records each request. `/o/missing.git/...` is a 404;
/// any other request is a 200 that echoes the request body, with headers
/// the relay must pass and headers it must drop.
#[derive(Clone, Default)]
struct Fake {
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Fake {
    async fn serve(&self) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().fallback(echo).with_state(self.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{addr}")
    }

    fn seen(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

async fn echo(State(fake): State<Fake>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let seen = Seen {
        method: parts.method.to_string(),
        uri: parts.uri.to_string(),
        headers: parts.headers.clone(),
    };
    fake.seen.lock().unwrap().push(seen);
    if parts.uri.path().starts_with("/o/missing.git/") {
        return (StatusCode::NOT_FOUND, "Repository not found.").into_response();
    }
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let headers = [
        (header::CONTENT_TYPE, "application/x-git-upload-pack-advertisement"),
        (header::CACHE_CONTROL, "no-cache"),
        (header::CONTENT_ENCODING, "identity"),
        (header::WWW_AUTHENTICATE, "Basic realm=\"GitHub\""),
        (header::SET_COOKIE, "session=1"),
        (header::HeaderName::from_static("x-upstream"), "1"),
    ];
    (StatusCode::OK, headers, body).into_response()
}

/// A body fed chunk by chunk from a channel: the test decides when each
/// chunk exists.
struct Chunks(mpsc::Receiver<Bytes>);

impl HttpBody for Chunks {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        self.0.poll_recv(cx).map(|c| c.map(|c| Ok(Frame::data(c))))
    }
}

/// The next data frame of `body`, or `None` at its end.
async fn next(body: &mut Body) -> Option<Bytes> {
    let frame = std::future::poll_fn(|cx| Pin::new(&mut *body).poll_frame(cx)).await;
    Some(frame?.unwrap().into_data().unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forwarded_request_has_the_upstreams_host_and_only_the_allowed_headers() {
    let fake = Fake::default();
    let upstream = fake.serve().await;
    let (relay, lines) = relay(&upstream).await;
    let resp = reqwest::Client::new()
        .get(format!("{relay}/o/r.git/info/refs?service=git-upload-pack"))
        .header(header::HOST, "fleetd.int.exe.xyz")
        .header(header::AUTHORIZATION, "Basic dXNlcjpwYXNz")
        .header(header::COOKIE, "session=x")
        .header(header::PROXY_AUTHORIZATION, "Basic eA==")
        .header("x-forwarded-for", "10.0.0.1")
        .header(header::ACCEPT, "*/*")
        .header(header::USER_AGENT, "git/2.47.0")
        .header("git-protocol", "version=2")
        .header(header::CONTENT_TYPE, "text/plain")
        .header(header::CONTENT_ENCODING, "identity")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut back: Vec<&str> = resp.headers().keys().map(header::HeaderName::as_str).collect();
    back.retain(|name| !matches!(*name, "date" | "content-length" | "transfer-encoding"));
    back.sort_unstable();
    assert_eq!(back, ["cache-control", "content-encoding", "content-type"]);
    let seen = fake.seen();
    let [seen] = seen.as_slice() else { panic!("{seen:?}") };
    assert_eq!(
        (seen.method.as_str(), seen.uri.as_str()),
        ("GET", "/o/r.git/info/refs?service=git-upload-pack")
    );
    assert_eq!(seen.headers[header::HOST], upstream.strip_prefix("http://").unwrap());
    let mut sent: Vec<&str> = seen.headers.keys().map(header::HeaderName::as_str).collect();
    sent.retain(|name| !matches!(*name, "host" | "content-length" | "transfer-encoding"));
    sent.sort_unstable();
    assert_eq!(sent, ["accept", "content-encoding", "content-type", "git-protocol", "user-agent"]);
    assert_eq!(seen.headers["git-protocol"], "version=2");
    let line = line(&lines, "GET o/r git-upload-pack").await;
    assert!(line.starts_with("git-relay GET o/r git-upload-pack 200 0 0 "), "{line}");
    assert!(line.split(' ').nth(7).unwrap().parse::<u64>().is_ok(), "{line}");
}

/// Sends `request` (a whole HTTP/1.1 request) to `relay` as it is, with no
/// client to resolve `..` or re-encode the path; the whole answer.
async fn raw(relay: &str, request: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut tcp =
        tokio::net::TcpStream::connect(relay.strip_prefix("http://").unwrap()).await.unwrap();
    tcp.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    tcp.read_to_string(&mut answer).await.unwrap();
    answer
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_off_the_table_gets_403_and_reaches_no_upstream() {
    let fake = Fake::default();
    let (relay, lines) = relay(&fake.serve().await).await;
    let targets = [
        "GET /api/v3/user",
        "GET /o/r/info/refs?service=git-upload-pack",
        "POST /o/r.git/git-upload-pack/../x",
        "POST /o/%2e%2e/r.git/git-upload-pack",
        "PUT /o/r.git/git-receive-pack",
    ];
    for target in targets {
        let request = format!(
            "{target} HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx"
        );
        let answer = raw(&relay, &request).await;
        assert!(answer.starts_with("HTTP/1.1 403 "), "{target}: {answer}");
        assert!(answer.ends_with(&format!("\r\n\r\n{REFUSED}")), "{target}: {answer}");
    }
    assert!(fake.seen().is_empty());
    let line = line(&lines, "POST /o/r.git/git-upload-pack/../x").await;
    assert!(line.starts_with("git-relay POST /o/r.git/git-upload-pack/../x - 403 0 0 "), "{line}");
    assert_eq!(lines.lock().unwrap().len(), targets.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_upstream_is_a_502_that_names_it_and_the_error() {
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let (relay, lines) = relay(&upstream).await;
    let resp = reqwest::Client::new()
        .post(format!("{relay}/o/r.git/git-receive-pack"))
        .body("0000")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    let body = resp.text().await.unwrap();
    let want = format!("daffy git relay: {upstream} unreachable: ");
    assert!(body.starts_with(&want) && body.len() > want.len() + 1, "{body}");
    let line = line(&lines, "POST o/r git-receive-pack").await;
    assert!(line.starts_with("git-relay POST o/r git-receive-pack 502 "), "{line}");
    assert!(line.contains(" error: "), "{line}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upstream_404_passes_through_and_the_line_has_the_hint() {
    let fake = Fake::default();
    let (relay, lines) = relay(&fake.serve().await).await;
    let resp = reqwest::Client::new()
        .get(format!("{relay}/o/missing.git/info/refs?service=git-receive-pack"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(resp.text().await.unwrap(), "Repository not found.");
    let line = line(&lines, "GET o/missing git-receive-pack").await;
    assert!(line.starts_with("git-relay GET o/missing git-receive-pack 404 0 21 "), "{line}");
    let hint = " hint: attach a github integration for o/missing: ssh exe.dev integrations add \
                github --name github-daffy-pm --repository o/missing --attach vm:daffy-pm";
    assert!(line.ends_with(hint), "{line}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_body_is_counted_up_and_its_echo_down() {
    let fake = Fake::default();
    let (relay, lines) = relay(&fake.serve().await).await;
    let pack = vec![7u8; 1 << 20];
    let resp = reqwest::Client::new()
        .post(format!("{relay}/o/r.git/git-upload-pack"))
        .header(header::CONTENT_TYPE, "application/x-git-upload-pack-request")
        .body(pack.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.bytes().await.unwrap(), pack);
    let line = line(&lines, "POST o/r git-upload-pack").await;
    assert!(line.starts_with("git-relay POST o/r git-upload-pack 200 1048576 1048576 "), "{line}");
}

/// A request body reaches the upstream while git still sends it, and a
/// response body reaches git while the upstream still sends it: the relay
/// holds neither. When git goes away, the upstream request is dropped.
#[tokio::test(flavor = "multi_thread")]
async fn bodies_stream_both_ways_and_a_closed_client_drops_the_upstream() {
    let (first_in, got_first) = oneshot::channel();
    let first_in = Arc::new(Mutex::new(Some(first_in)));
    let (down, rx) = mpsc::channel::<Bytes>(1);
    let rx = Arc::new(Mutex::new(Some(rx)));
    let app = Router::new().fallback(move |req: Request| {
        let (first_in, rx) = (first_in.clone(), rx.clone());
        async move {
            let mut body = req.into_body();
            let first = next(&mut body).await.unwrap();
            let _ = first_in.lock().unwrap().take().unwrap().send(first);
            while next(&mut body).await.is_some() {}
            let rx = rx.lock().unwrap().take().unwrap();
            Body::new(Chunks(rx))
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let (relay, lines) = relay(&upstream).await;

    let (up, chunks) = mpsc::channel::<Bytes>(1);
    let send = reqwest::Client::new()
        .post(format!("{relay}/o/r.git/git-receive-pack"))
        .body(reqwest::Body::wrap(Chunks(chunks)))
        .send();
    let send = tokio::spawn(send);
    up.send(Bytes::from_static(b"first")).await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(10), got_first).await;
    assert_eq!(first.unwrap().unwrap(), "first", "the first chunk waited for the rest");
    up.send(Bytes::from_static(b"rest")).await.unwrap();
    drop(up);

    down.send(Bytes::from_static(b"head")).await.unwrap();
    let mut resp = send.await.unwrap().unwrap();
    let chunk = tokio::time::timeout(Duration::from_secs(10), resp.chunk()).await;
    assert_eq!(chunk.unwrap().unwrap().unwrap(), "head", "the response waited for its end");
    drop(resp);
    // A server sees a closed connection when it writes: feed the upstream
    // until its body is gone.
    let more = async { while down.send(Bytes::from_static(b"more")).await.is_ok() {} };
    let closed = tokio::time::timeout(Duration::from_secs(10), more).await;
    assert!(closed.is_ok(), "the upstream request outlived git's");
    let line = line(&lines, "POST o/r git-receive-pack").await;
    assert!(line.starts_with("git-relay POST o/r git-receive-pack 200 9 "), "{line}");
    assert!(line.ends_with(" error: git closed the connection"), "{line}");
}

#[test]
fn an_upstream_is_an_http_url_with_a_host_and_an_optional_path_prefix() {
    let sink: Sink = Arc::new(|_: &str| {});
    for bad in [
        "github.int.exe.xyz",
        "ftp://github.int.exe.xyz",
        "https://u:p@github.int.exe.xyz",
        "https://u:p@github.int.exe.xyz/v1",
        "https://github.int.exe.xyz/?x=1",
        "https://github.int.exe.xyz/v1?x=1",
        "https://github.int.exe.xyz/v1#f",
        "https://github.int.exe.xyz/v1/../x",
        "https://github.int.exe.xyz/v1/./x",
        "https://github.int.exe.xyz/v1\\x",
    ] {
        let Err(e) = Relay::new(bad, AGENT, sink.clone()) else { panic!("{bad} was taken") };
        assert!(e.starts_with(&format!("--upstream {bad}: ")) && e.contains("\nhint: "), "{e}");
    }
    let relay = Relay::new("https://github.int.exe.xyz/", AGENT, sink.clone()).unwrap();
    assert_eq!(relay.upstream, "https://github.int.exe.xyz");
    let relay = Relay::new("https://github.int.exe.xyz/o/", AGENT, sink.clone()).unwrap();
    assert_eq!(relay.upstream, "https://github.int.exe.xyz/o");
    let relay = Relay::new("https://github.int.exe.xyz/o", AGENT, sink.clone()).unwrap();
    assert_eq!(relay.upstream, "https://github.int.exe.xyz/o");
    let relay = Relay::new("https://example.invalid/v1/git", AGENT, sink).unwrap();
    assert_eq!(relay.upstream, "https://example.invalid/v1/git");
}

#[test]
fn git_relay_refuses_a_listen_address_off_loopback_and_a_bad_upstream() {
    let agentd = |args: &[&str]| {
        let mut err = Vec::new();
        let args = ["agentd", "git-relay"].into_iter().chain(args.iter().copied());
        let code = crate::run(args, None, &mut Vec::new(), &mut err);
        (code, String::from_utf8(err).unwrap())
    };
    let up = "https://github.int.exe.xyz";
    for listen in ["0.0.0.0:7418", "[::]:7418", "10.0.0.1:7418"] {
        let (code, err) = agentd(&["--listen", listen, "--upstream", up]);
        assert_eq!(code, crate::exit::USAGE, "{err}");
        assert!(err.contains("is not a loopback address\nhint: "), "{err}");
    }
    let (code, err) = agentd(&["--listen", "127.0.0.1:0", "--upstream", "https://h/v1/../x"]);
    assert_eq!(code, crate::exit::USAGE, "{err}");
    assert!(err.starts_with("agentd: git-relay: --upstream https://h/v1/../x: "), "{err}");
}

/// The idle the tests below lower the relay to: long enough that a frame
/// every [`EVERY`] is never silence, short enough to end a test fast.
const SHORT: Duration = Duration::from_millis(200);

/// How often a slow peer passes a frame.
const EVERY: Duration = Duration::from_millis(50);

/// An upstream that never answers, answers with one frame and no end, or
/// sends eight frames 50 ms apart, by its path.
async fn slowly(req: Request) -> Response {
    let path = req.uri().path().to_owned();
    let _ = axum::body::to_bytes(req.into_body(), usize::MAX).await;
    if path.starts_with("/o/silent.git/") {
        tokio::time::sleep(Duration::from_secs(30)).await;
        return (StatusCode::OK, "late").into_response();
    }
    let (tx, rx) = mpsc::channel(1);
    let (frames, hold) = if path.starts_with("/o/stall.git/") {
        (1, Duration::from_secs(30))
    } else {
        (8, Duration::ZERO)
    };
    tokio::spawn(async move {
        for _ in 0..frames {
            let _ = tx.send(Bytes::from_static(b"pack")).await;
            tokio::time::sleep(EVERY).await;
        }
        tokio::time::sleep(hold).await;
    });
    (StatusCode::OK, Body::new(Chunks(rx))).into_response()
}

/// [`slowly`] on a free loopback port.
async fn slow_upstream() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, Router::new().fallback(slowly)).await });
    format!("http://{addr}")
}

/// A relay to `upstream` with [`SHORT`] bounds, for a direct `handle`.
fn short_relay(upstream: &str) -> Arc<Relay> {
    let sink: Sink = Arc::new(|_: &str| {});
    let mut relay = Relay::new(upstream, AGENT, sink).unwrap();
    relay.idle = SHORT;
    Arc::new(relay)
}

/// One `POST` of `path` to `relay`, as git sends it.
async fn push(relay: &Arc<Relay>, path: &str) -> Response {
    let req =
        Request::builder().method("POST").uri(path).body(Body::from("0000")).expect("a request");
    super::handle(State(relay.clone()), req).await
}

/// A push whose body takes longer than `IDLE` in all, a frame every
/// [`EVERY`], still reaches the upstream: the bound is on silence, never
/// on a total (daffy-e0659f).
#[tokio::test(flavor = "multi_thread")]
async fn an_upload_slower_than_idle_still_reaches_the_upstream() {
    let fake = Fake::default();
    let (relay, lines) = relay_with(&fake.serve().await, |r| r.idle = SHORT).await;
    let (up, chunks) = mpsc::channel::<Bytes>(1);
    let feed = tokio::spawn(async move {
        for _ in 0..8 {
            up.send(Bytes::from_static(b"pack")).await.unwrap();
            tokio::time::sleep(EVERY).await;
        }
    });
    let resp = reqwest::Client::new()
        .post(format!("{relay}/o/r.git/git-receive-pack"))
        .body(reqwest::Body::wrap(Chunks(chunks)))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "400 ms of upload over a 200 ms idle");
    assert_eq!(resp.bytes().await.unwrap().len(), 32, "the echo of the whole body");
    feed.await.unwrap();
    let line = line(&lines, "POST o/r git-receive-pack").await;
    assert!(line.starts_with("git-relay POST o/r git-receive-pack 200 32 32 "), "{line}");
}

/// A silent upstream is cut at `IDLE`, before its headers and in its body,
/// while one that keeps sending goes on (daffy-e0659f). `handle` is called
/// directly: the connection bound is the same short one here, and it would
/// close git's side before the answer lands.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_upstream_is_cut_at_idle_before_and_in_its_answer() {
    let relay = short_relay(&slow_upstream().await);

    let resp = push(&relay, "/o/silent.git/git-receive-pack").await;
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let body = String::from_utf8_lossy(&body).into_owned();
    assert!(body.contains("no byte either way"), "{body}");

    let resp = push(&relay, "/o/stall.git/git-receive-pack").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();
    let first = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
    assert!(first.is_some(), "the first frame came");
    let cut = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
    let e = cut.expect("the body ends at the idle bound").expect_err("with an error");
    assert!(e.to_string().contains("no byte either way"), "{e}");
}

/// An answer whose frames take longer than `IDLE` in all still comes
/// through (daffy-e0659f).
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_slower_than_idle_still_reaches_git() {
    let relay = short_relay(&slow_upstream().await);
    let resp = push(&relay, "/o/slow.git/git-receive-pack").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body.len(), 32, "every frame came back");
}
