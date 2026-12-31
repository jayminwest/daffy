//! A relay to an upstream with a path prefix (`daffy-1884e6`).

use axum::http::{StatusCode, header};
use tokio::net::TcpListener;

use super::{Fake, line, relay};

/// An upstream with a path prefix, written with a trailing `/`, gets the
/// prefix before the request's path and query with no double slash; `Host`
/// is the upstream's host and port alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_path_prefixed_upstream_gets_the_prefix_before_the_request_path() {
    let fake = Fake::default();
    let origin = fake.serve().await;
    let (relay, lines) = relay(&format!("{origin}/v1/git/")).await;
    let resp = reqwest::Client::new()
        .get(format!("{relay}/o/r.git/info/refs?service=git-upload-pack"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let seen = fake.seen();
    let [seen] = seen.as_slice() else { panic!("{seen:?}") };
    assert_eq!(
        (seen.method.as_str(), seen.uri.as_str()),
        ("GET", "/v1/git/o/r.git/info/refs?service=git-upload-pack")
    );
    assert_eq!(seen.headers[header::HOST], origin.strip_prefix("http://").unwrap());
    let line = line(&lines, "GET o/r git-upload-pack").await;
    assert!(line.starts_with("git-relay GET o/r git-upload-pack 200 0 0 "), "{line}");
}

/// A `502` names the upstream's base URL, path prefix included.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_prefixed_upstream_is_a_502_that_names_its_base_url() {
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let upstream = format!("{origin}/v1/git");
    let (relay, lines) = relay(&upstream).await;
    let resp = reqwest::Client::new()
        .get(format!("{relay}/o/r.git/info/refs?service=git-upload-pack"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    let body = resp.text().await.unwrap();
    let want = format!("daffy git relay: {upstream} unreachable: ");
    assert!(body.starts_with(&want) && body.len() > want.len() + 1, "{body}");
    let line = line(&lines, "GET o/r git-upload-pack").await;
    assert!(line.starts_with("git-relay GET o/r git-upload-pack 502 "), "{line}");
}
