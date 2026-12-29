//! The git proxy's [`IDLE`](daffy_core::relay::IDLE) bound is on silence,
//! never on a total: a slow push goes on while its bytes move, and a peer
//! that stops is cut (daffy-e0659f). The tests' idle is a few hundred
//! milliseconds, so each of them ends in well under a second.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, HttpBody};
use axum::http::StatusCode;
use axum::routing::get;
use daffy_core::relay::{self, UPLOAD};
use futures_core::Stream;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::body::{Download, Journal, Upload};

/// The tests' [`IDLE`](daffy_core::relay::IDLE): short enough to end a test
/// fast, long enough that a frame every 50 ms is never silence.
const IDLE: Duration = Duration::from_millis(200);

/// How often a slow peer passes a frame.
const EVERY: Duration = Duration::from_millis(50);

/// The frames of a body a test feeds: one `send` is one frame, and the body
/// ends when the sender drops.
struct Frames(mpsc::Receiver<std::io::Result<Bytes>>);

impl Stream for Frames {
    type Item = std::io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

/// `body`'s frames on their way to GitHub, with a progress mark the
/// request's silence bound reads.
fn upload(body: Body, moved: &relay::Progress) -> Upload {
    let bytes = Arc::default();
    Upload::new(Bytes::new(), body, bytes, UPLOAD, moved.clone())
}

/// `resp`'s body as the proxy streams it back to git.
fn download(resp: reqwest::Response, idle: Duration) -> Download {
    let journal = Journal::new("git pm POST o/r git-receive-pack".to_owned(), Instant::now());
    let (body, tail) = (reqwest::Body::from(resp), String::new());
    Download::new(body, journal, StatusCode::OK, tail, None, None, idle)
}

/// Every frame of `upload` passed, as hyper does, and how many there were.
async fn passed(upload: Upload) -> Result<usize, axum::Error> {
    let mut upload = std::pin::pin!(upload);
    let mut count = 0;
    while let Some(frame) = std::future::poll_fn(|cx| upload.as_mut().poll_frame(cx)).await {
        frame?;
        count += 1;
    }
    Ok(count)
}

/// Every byte of `download`, or the error that ended it.
async fn read_all(download: Download) -> Result<Vec<u8>, axum::Error> {
    let mut download = std::pin::pin!(download);
    let mut all = Vec::new();
    while let Some(frame) = std::future::poll_fn(|cx| download.as_mut().poll_frame(cx)).await {
        if let Some(data) = frame?.data_ref() {
            all.extend_from_slice(data);
        }
    }
    Ok(all)
}

/// A peer whose `/slow` sends eight frames 50 ms apart, and whose `/stall`
/// sends one and then nothing.
async fn peer() -> String {
    let app = Router::new()
        .route("/slow", get(|| async { frames(8, Duration::ZERO) }))
        .route("/stall", get(|| async { frames(1, Duration::from_secs(30)) }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

/// `n` frames, one every [`EVERY`]: longer than [`IDLE`] in all. After the
/// last the body ends at once, or waits `hold` with nothing more: a peer
/// that stopped.
fn frames(n: usize, hold: Duration) -> Body {
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        for _ in 0..n {
            let _ = tx.send(Ok::<Bytes, std::io::Error>(Bytes::from_static(b"pack"))).await;
            tokio::time::sleep(EVERY).await;
        }
        tokio::time::sleep(hold).await;
    });
    Body::from_stream(Frames(rx))
}

/// A push whose body takes longer than [`IDLE`] in all, a frame every
/// [`EVERY`], still goes on; one whose frames stop is cut at [`IDLE`].
#[tokio::test]
async fn a_slow_upload_over_idle_goes_on_and_a_stalled_one_is_cut() {
    let (tx, rx) = mpsc::channel(1);
    let feed = tokio::spawn(async move {
        for _ in 0..8 {
            tx.send(Ok(Bytes::from_static(b"pack"))).await.unwrap();
            tokio::time::sleep(EVERY).await;
        }
    });
    let moved = relay::Progress::default();
    let slow = upload(Body::from_stream(Frames(rx)), &moved);
    let count = relay::silent(passed(slow), &moved, IDLE).await;
    let count = count.expect("400 ms of frames is not silence");
    assert_eq!(count.unwrap(), 8, "every frame went");
    feed.await.unwrap();

    // The sender stays open: the body never ends, so only the idle bound
    // can end it.
    let (tx, rx) = mpsc::channel(1);
    tx.send(Ok(Bytes::from_static(b"pack"))).await.unwrap();
    let moved = relay::Progress::default();
    let stalled = upload(Body::from_stream(Frames(rx)), &moved);
    let why = relay::silent(passed(stalled), &moved, IDLE).await;
    let why = why.expect_err("a stalled upload is cut at the idle bound");
    assert!(why.contains("no byte either way"), "{why}");
    drop(tx);
}

/// An answer whose frames take longer than [`IDLE`] in all still comes
/// through; one that stops after its first frame is cut at [`IDLE`].
#[tokio::test]
async fn a_slow_answer_over_idle_goes_on_and_a_stalled_one_is_cut() {
    let url = peer().await;
    let slow = reqwest::get(format!("{url}/slow")).await.unwrap();
    let got = read_all(download(slow, IDLE)).await;
    let got = got.expect("400 ms of frames is not silence");
    assert_eq!(got.len(), 32, "every frame came back");

    let stalled = reqwest::get(format!("{url}/stall")).await.unwrap();
    let why = read_all(download(stalled, IDLE)).await;
    let why = why.expect_err("a stalled answer is cut at the idle bound");
    assert!(why.to_string().contains("no byte either way"), "{why}");
}
