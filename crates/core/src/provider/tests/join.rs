//! SSE join and stream timeouts, from byte fixtures. Timeouts run on tokio's
//! paused clock: no wall-time sleeps.

use std::collections::VecDeque;
use std::time::Duration;

use serde_json::{Value as Json, json};
use tokio::time::Instant;

use super::super::openrouter::{Chunks, read_stream};
use super::super::sse::join;
use super::super::{ErrorClass, ProviderError, StopReason, TimeoutPhase};

const RECORDED: &str = include_str!("../testdata/thinking_tool_use.sse");

fn ev(j: &Json) -> String {
    format!("event: {}\ndata: {j}\n\n", j["type"].as_str().unwrap())
}

fn start() -> String {
    ev(&json!({"type": "message_start", "message": {"id": "msg_1", "provider": "Amazon Bedrock",
        "usage": {"input_tokens": 10, "output_tokens": 1, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}}))
}

fn block(i: u64, b: &Json) -> String {
    ev(&json!({"type": "content_block_start", "index": i, "content_block": b}))
}

fn delta(i: u64, d: &Json) -> String {
    ev(&json!({"type": "content_block_delta", "index": i, "delta": d}))
}

fn stop(i: u64) -> String {
    ev(&json!({"type": "content_block_stop", "index": i}))
}

fn end(reason: &str) -> String {
    ev(
        &json!({"type": "message_delta", "delta": {"stop_reason": reason}, "usage": {"output_tokens": 9}}),
    ) + &ev(&json!({"type": "message_stop"}))
}

#[test]
fn a_recorded_stream_joins_to_the_final_message_with_signatures() {
    // The expected message, folded from the recording's deltas by hand.
    let (mut thinking, mut signature, mut text, mut input) =
        (String::new(), String::new(), String::new(), String::new());
    for line in RECORDED.lines().filter_map(|l| l.strip_prefix("data: ")) {
        let d = &serde_json::from_str::<Json>(line).unwrap()["delta"];
        let s = |k: &str| d[k].as_str().unwrap_or_default().to_owned();
        match d["type"].as_str() {
            Some("thinking_delta") => thinking += &s("thinking"),
            Some("signature_delta") => signature += &s("signature"),
            Some("text_delta") => text += &s("text"),
            Some("input_json_delta") => input += &s("partial_json"),
            _ => {}
        }
    }
    let r = join(RECORDED.as_bytes()).unwrap();
    let c = r.content.as_array().unwrap();
    assert_eq!(c.len(), 3);
    assert_eq!(c[0], json!({"type": "thinking", "thinking": thinking, "signature": signature}));
    assert!(signature.len() > 100);
    assert_eq!(c[1]["text"], json!(text));
    assert_eq!(c[2]["type"], "tool_use");
    assert_eq!(c[2]["input"], serde_json::from_str::<Json>(&input).unwrap());
    assert_eq!(c[2]["input"], json!({"path": "/etc/hosts"}));
    assert_eq!(r.stop_reason, StopReason::ToolUse);
    assert_eq!(r.upstream.as_deref(), Some("Amazon Bedrock"));
    assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (597, 165));
    assert!(r.usage.cost.is_some());
    assert!(r.id.starts_with("msg_"));
}

#[test]
fn chunking_does_not_change_the_join() {
    let crlf = RECORDED.replace('\n', "\r\n");
    let whole = join(RECORDED.as_bytes()).unwrap();
    let mut j = super::super::sse::Joiner::default();
    for b in crlf.as_bytes() {
        j.push(std::slice::from_ref(b)).unwrap();
    }
    assert_eq!(j.finish().unwrap(), whole);
}

#[test]
fn an_unknown_block_is_kept_raw_and_known_deltas_apply() {
    let raw = json!({"type": "redacted_thinking", "data": "EmwKAhgBEgy3va3pzix"});
    let future = json!({"type": "future_block", "text": "a", "extra": [1, 2]});
    let s = start()
        + ": keepalive comment\n\n"
        + &block(0, &raw)
        + &stop(0)
        + &block(1, &future)
        + &delta(1, &json!({"type": "text_delta", "text": "b"}))
        + &stop(1)
        + &end("end_turn");
    let r = join(s.as_bytes()).unwrap();
    assert_eq!(r.content, json!([raw, {"type": "future_block", "text": "ab", "extra": [1, 2]}]));
    assert_eq!(r.stop_reason, StopReason::EndTurn);
}

#[test]
fn an_unknown_delta_type_is_rejected() {
    let s = start()
        + &block(0, &json!({"type": "text", "text": ""}))
        + &delta(0, &json!({"type": "citations_delta"}));
    let err = join(s.as_bytes()).unwrap_err();
    assert_eq!(err.code(), "rejected");
    assert!(err.to_string().contains("citations_delta"));
}

#[test]
fn an_error_event_is_an_upstream_down_error_with_its_type() {
    let s = start()
        + &ev(&json!({"type": "error", "error": {"type": "overloaded_error", "message": "busy"}}));
    let err = join(s.as_bytes()).unwrap_err();
    assert_eq!(err.code(), "upstream");
    assert_eq!(err.class(), ErrorClass::UpstreamDown);
    assert!(err.to_string().contains("overloaded_error"));
}

#[test]
fn a_stream_that_stops_after_three_deltas_is_transport() {
    let text = |t: &str| delta(0, &json!({"type": "text_delta", "text": t}));
    let s = start()
        + &block(0, &json!({"type": "text", "text": ""}))
        + &text("a")
        + &text("b")
        + &text("c");
    assert_eq!(join(s.as_bytes()).unwrap_err().code(), "transport");
}

#[test]
fn max_tokens_removes_a_cut_tool_use() {
    let tool = json!({"type": "tool_use", "id": "t1", "name": "read", "input": {}});
    let head =
        start() + &block(0, &json!({"type": "text", "text": "ok"})) + &stop(0) + &block(1, &tool);
    // No content_block_stop for the tool_use.
    let open = head.clone()
        + &delta(1, &json!({"type": "input_json_delta", "partial_json": "{\"pa"}))
        + &end("max_tokens");
    // Stopped, but the input does not parse.
    let bad = head
        + &delta(1, &json!({"type": "input_json_delta", "partial_json": "{\"pa"}))
        + &stop(1)
        + &end("max_tokens");
    for s in [open, bad] {
        let r = join(s.as_bytes()).unwrap();
        assert_eq!(r.stop_reason, StopReason::MaxTokens);
        assert_eq!(r.content, json!([{"type": "text", "text": "ok"}]));
    }
}

#[test]
fn a_complete_tool_use_survives_max_tokens_and_empty_input_is_an_object() {
    let tool = json!({"type": "tool_use", "id": "t1", "name": "now", "input": {}});
    let s = start()
        + &block(0, &tool)
        + &delta(0, &json!({"type": "input_json_delta", "partial_json": ""}))
        + &stop(0)
        + &end("max_tokens");
    let r = join(s.as_bytes()).unwrap();
    assert_eq!(r.content, json!([tool]));
}

#[test]
fn bad_tool_input_without_max_tokens_is_an_upstream_error() {
    let tool = json!({"type": "tool_use", "id": "t1", "name": "read", "input": {}});
    let s = start()
        + &block(0, &tool)
        + &delta(0, &json!({"type": "input_json_delta", "partial_json": "{"}))
        + &stop(0)
        + &end("tool_use");
    assert_eq!(join(s.as_bytes()).unwrap_err().code(), "upstream");
}

#[test]
fn malformed_events_are_upstream_errors() {
    for s in [
        start() + &delta(3, &json!({"type": "text_delta", "text": "x"})),
        start() + "data: {not json\n\n",
        start() + &ev(&json!({"type": "content_block_start", "index": 0, "content_block": "x"})),
        start() + &ev(&json!({"type": "content_block_stop"})),
    ] {
        assert_eq!(join(s.as_bytes()).unwrap_err().code(), "upstream", "{s}");
    }
    assert_eq!(join(b"data: \xff\xfe\n\n").unwrap_err().code(), "upstream");
}

#[test]
fn usage_sums_cache_writes_and_reads_cost() {
    let s = ev(
        &json!({"type": "message_start", "message": {"id": "m", "usage": {"input_tokens": 3,
            "cache_read_input_tokens": 7, "cache_creation": {"ephemeral_5m_input_tokens": 2, "ephemeral_1h_input_tokens": 5}}}}),
    ) + &ev(
        &json!({"type": "message_delta", "delta": {"stop_reason": "refusal"}, "usage": {"output_tokens": 4, "cost": 0.25}}),
    ) + "data: {\"type\":\"message_stop\"}\n\n";
    let r = join(s.as_bytes()).unwrap();
    assert_eq!(
        (
            r.usage.input_tokens,
            r.usage.output_tokens,
            r.usage.cache_read_tokens,
            r.usage.cache_write_tokens
        ),
        (3, 4, 7, 7)
    );
    assert_eq!(r.usage.cost, Some(0.25));
    assert_eq!(r.stop_reason, StopReason::Refusal);
    assert_eq!(r.upstream, None);
}

/// Chunks that each arrive after a delay. `None` delay: the source hangs.
struct Timed(VecDeque<(Option<Duration>, Vec<u8>)>);

impl Chunks for Timed {
    async fn next(&mut self) -> Result<Option<Vec<u8>>, ProviderError> {
        let Some((delay, bytes)) = self.0.pop_front() else { return Ok(None) };
        match delay {
            Some(d) => tokio::time::sleep(d).await,
            None => std::future::pending::<()>().await,
        }
        Ok(Some(bytes))
    }
}

#[tokio::test(start_paused = true)]
async fn no_event_for_the_idle_timeout_is_transport() {
    let mut src =
        Timed(VecDeque::from([(Some(Duration::ZERO), start().into_bytes()), (None, vec![])]));
    let began = Instant::now();
    let idle = Duration::from_secs(120);
    let total = Duration::from_mins(15);
    let err = read_stream(&mut src, idle, total, began + total).await.unwrap_err();
    assert_eq!(err.code(), "transport");
    assert!(err.to_string().contains("idle_timeout"));
}

#[tokio::test(start_paused = true)]
async fn pings_past_the_total_timeout_are_their_own_class() {
    let ping = ev(&json!({"type": "ping"})).into_bytes();
    let pings = (0..100).map(|_| (Some(Duration::from_secs(10)), ping.clone()));
    let mut src =
        Timed(std::iter::once((Some(Duration::ZERO), start().into_bytes())).chain(pings).collect());
    let began = Instant::now();
    let idle = Duration::from_secs(30);
    let total = Duration::from_mins(1);
    let err = read_stream(&mut src, idle, total, began + total).await.unwrap_err();
    assert_eq!(err.code(), "total_timeout");
    assert_eq!(err.class(), ErrorClass::UpstreamFails, "a slow stream is not an outage");
    assert!(
        matches!(&err, ProviderError::TotalTimeout { phase: TimeoutPhase::Streaming, .. }),
        "{err}"
    );
    assert_eq!(began.elapsed(), Duration::from_mins(1));
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_sends_nothing_before_the_total_timeout_is_no_response() {
    let mut src = Timed(VecDeque::from([(None, vec![])]));
    let began = Instant::now();
    let idle = Duration::from_secs(120);
    let total = Duration::from_secs(1);
    let err = read_stream(&mut src, idle, total, began + total).await.unwrap_err();
    assert!(
        matches!(&err, ProviderError::TotalTimeout { phase: TimeoutPhase::NoResponse, .. }),
        "{err}"
    );
    assert_eq!(err.class(), ErrorClass::UpstreamFails);
    assert!(err.to_string().contains("provider.total_timeout"), "{err}");
}

#[tokio::test(start_paused = true)]
async fn slow_but_steady_streams_complete() {
    let s =
        start() + &block(0, &json!({"type": "text", "text": "hi"})) + &stop(0) + &end("end_turn");
    let mut src = Timed(
        s.lines().map(|l| (Some(Duration::from_secs(60)), format!("{l}\n").into_bytes())).collect(),
    );
    let total = Duration::from_hours(1);
    let r = read_stream(&mut src, Duration::from_secs(120), total, Instant::now() + total)
        .await
        .unwrap();
    assert_eq!(r.content, json!([{"type": "text", "text": "hi"}]));
}
