//! `model_calls.upstream_error` through fleetd's port (daffy-0f5f95): a
//! failed upstream attempt keeps its status and the type of a stream `error`
//! event, and never the event's message, so an outage reads back per
//! upstream (`fleetd/model-proxy.md`, "Calls table").

use std::time::Duration;

use super::fake::{http, sse};
use super::{World, body, world, world_at};
use crate::tests::unused_port;

const WAIT: Duration = Duration::from_millis(300);

impl World {
    /// `(status, upstream_error)` of the newest `model_calls` row.
    fn newest_row(&self) -> (Option<i64>, Option<String>) {
        let db = self.fleetd.fleet().reader().unwrap();
        let sql = "SELECT status, upstream_error FROM model_calls ORDER BY id DESC LIMIT 1";
        db.db().query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    }

    /// How many rows' `upstream_error` holds `needle`.
    fn with_error(&self, needle: &str) -> i64 {
        let db = self.fleetd.fleet().reader().unwrap();
        let sql = "SELECT COUNT(*) FROM model_calls WHERE upstream_error LIKE ?1";
        let pattern = format!("%{needle}%");
        db.db().query_row(sql, [pattern.as_str()], |r| r.get(0)).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_that_answered_has_no_upstream_error() {
    let mut w = world(WAIT, &[("pm", "")]).await;
    w.up.respond(sse(0.0));
    assert_eq!(w.logged_call("pm", &body("m4", 1)).await.0, 200);
    w.settled().await;
    assert_eq!(w.newest_row(), (Some(200), None));
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_error_event_keeps_its_type_but_not_its_message() {
    let mut w = world(WAIT, &[("pm", "")]).await;
    let event = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded; key sk-live-0123456789\"}}\n\n";
    w.up.respond(http("200 OK", "content-type: text/event-stream\r\n", event));
    let (status, headers, got) = w.logged_call("pm", &body("m4", 1)).await;
    assert_eq!(status, 200);
    assert!(headers.get("x-daffy-upstream").is_none());
    assert_eq!(got.as_slice(), event.as_bytes(), "the stream passes through unchanged");
    w.settled().await;
    assert_eq!(w.newest_row(), (Some(200), Some("overloaded_error".into())));
    // The event's message never reaches the row, so its key cannot either.
    assert_eq!((w.with_error("sk-"), w.with_error("key")), (0, 0));
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_error_status_keeps_its_status_and_has_no_error_type() {
    let mut w = world(WAIT, &[("pm", "")]).await;
    let answer = "{\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\"}}";
    w.up.respond(http("429 Too Many Requests", "retry-after: 3\r\n", answer));
    let (status, headers, _) = w.logged_call("pm", &body("m4", 1)).await;
    assert_eq!(status, 429);
    assert_eq!(headers["x-daffy-upstream"], "1");
    w.settled().await;
    assert_eq!(w.newest_row(), (Some(429), None));
    w.up.respond(http("503 Service Unavailable", "content-type: application/json\r\n", answer));
    let (status, headers, _) = w.logged_call("pm", &body("m4", 2)).await;
    assert_eq!(status, 503);
    assert_eq!(headers["x-daffy-upstream"], "1");
    w.settled().await;
    assert_eq!(w.newest_row(), (Some(503), None));
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upstream_that_cannot_be_reached_is_502_with_no_error_type() {
    let url = format!("http://127.0.0.1:{}/v1/messages", unused_port());
    let mut w = world_at(WAIT, &[("pm", "")], Some(url)).await;
    let (status, headers, _) = w.logged_call("pm", &body("m4", 1)).await;
    assert_eq!(status, 502);
    assert_eq!(headers["x-daffy-upstream"], "1");
    w.settled().await;
    assert_eq!(w.newest_row(), (Some(502), None));
    w.fleetd.stop().await;
}
