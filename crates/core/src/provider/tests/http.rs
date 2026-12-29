//! `OpenRouter`, `Record` and `Replay` against a local HTTP server.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value as Json, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use super::super::*;
use super::{cfg, request, user};
use crate::Seq;

const RECORDED: &str = include_str!("../testdata/thinking_tool_use.sse");

/// One request as the server saw it.
struct Seen {
    head: String,
    body: Vec<u8>,
}

/// Serve one canned HTTP response per connection, in order.
async fn serve(responses: Vec<Vec<u8>>) -> (String, mpsc::UnboundedReceiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        for resp in responses {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let split = loop {
                let n = sock.read(&mut chunk).await.unwrap();
                buf.extend_from_slice(&chunk[..n]);
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let head = String::from_utf8_lossy(&buf[..split]).to_lowercase();
            let len: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .map_or(0, |v| v.trim().parse().unwrap());
            while buf.len() < split + len {
                let n = sock.read(&mut chunk).await.unwrap();
                buf.extend_from_slice(&chunk[..n]);
            }
            let _ = tx.send(Seen { head, body: buf[split..].to_vec() });
            sock.write_all(&resp).await.unwrap();
            sock.shutdown().await.unwrap();
        }
    });
    (url, rx)
}

fn http(status: &str, headers: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn sse(body: &str) -> Vec<u8> {
    http("200 OK", "content-type: text/event-stream\r\n", body)
}

fn client(url: &str) -> OpenRouter {
    OpenRouter::new(
        ProviderConfig { base_url: url.into(), ..cfg() },
        Some(ApiKey::new("sk-test-key".into())),
    )
    .unwrap()
}

/// A client through fleetd: no key.
fn via_fleetd(url: &str) -> OpenRouter {
    OpenRouter::new(ProviderConfig { base_url: url.into(), ..cfg() }, None).unwrap()
}

/// Serve one connection that reads the request and never answers, so the call
/// runs past `provider.total_timeout`.
async fn hang() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut chunk = [0u8; 4096];
        let _ = sock.read(&mut chunk).await;
        std::future::pending::<()>().await;
    });
    url
}

#[tokio::test]
async fn through_fleetd_a_call_names_its_step_and_sends_no_key() {
    let (url, mut seen) = serve(vec![sse(RECORDED)]).await;
    let req = request(vec![user("read /etc/hosts")]);
    via_fleetd(&url).call(&req, Seq(17), 2).await.unwrap();
    let got = seen.recv().await.unwrap();
    assert!(got.head.contains("\r\nx-daffy-step: 17\r\n"), "{}", got.head);
    assert!(got.head.contains("\r\nx-daffy-attempt: 2\r\n"), "{}", got.head);
    assert!(!got.head.contains("authorization"), "{}", got.head);
    assert!(!got.head.contains("x-daffy-agent"), "{}", got.head);
    assert_eq!(got.body, serialize(&req, &cfg()));
}

#[tokio::test]
async fn through_fleetd_a_call_names_its_agent_and_with_a_key_it_does_not() {
    let (url, mut seen) = serve(vec![sse(RECORDED), sse(RECORDED)]).await;
    let req = request(vec![user("hi")]);
    via_fleetd(&url).for_agent("pm/sub-12").call(&req, Seq(3), 1).await.unwrap();
    let got = seen.recv().await.unwrap();
    assert!(got.head.contains("\r\nx-daffy-agent: pm/sub-12\r\n"), "{}", got.head);
    client(&url).for_agent("pm").call(&req, Seq(4), 1).await.unwrap();
    let got = seen.recv().await.unwrap();
    assert!(!got.head.contains("x-daffy-agent"), "{}", got.head);
}

#[tokio::test]
async fn through_fleetd_refusals_the_edge_and_the_upstream_get_their_classes() {
    let refusal = r#"{"type":"error","error":{"type":"daffy_refused","code":"kill_switch","message":"kill_switch: on"}}"#;
    let (url, mut seen) = serve(vec![
        http("403 Forbidden", "x-daffy-refused: 1\r\n", refusal),
        http("503 Service Unavailable", "", "replica behind"),
        http("503 Service Unavailable", "x-daffy-upstream: 1\r\n", ""),
        http("529 Overloaded", "x-daffy-upstream: 1\r\n", "{}"),
    ])
    .await;
    let p = via_fleetd(&url);
    let req = request(vec![]);
    let err = p.call(&req, Seq(1), 1).await.unwrap_err();
    assert!(
        matches!(&err, ProviderError::Refused { reason } if reason == "kill_switch: on"),
        "{err}"
    );
    for want in [ErrorClass::Unreachable, ErrorClass::UpstreamDown, ErrorClass::UpstreamDown] {
        assert_eq!(p.call(&req, Seq(1), 1).await.unwrap_err().class(), want);
    }
    assert!(seen.recv().await.is_some());
}

#[tokio::test]
async fn a_refusal_is_refused_before_its_status_also_with_a_key() {
    let (url, _seen) = serve(vec![http("200 OK", "x-daffy-refused: 1\r\n", "budget")]).await;
    let err = client(&url).call(&request(vec![]), Seq(1), 1).await.unwrap_err();
    assert_eq!(err.class(), ErrorClass::Refused);
}

#[tokio::test]
async fn a_call_posts_the_serialized_body_and_joins_the_stream() {
    let (url, mut seen) = serve(vec![sse(RECORDED)]).await;
    let req = request(vec![user("read /etc/hosts")]);
    let r = client(&url).call(&req, Seq(1), 1).await.unwrap();
    assert_eq!(r.stop_reason, StopReason::ToolUse);
    let got = seen.recv().await.unwrap();
    assert!(got.head.starts_with("post /api/v1/messages "), "{}", got.head);
    assert!(got.head.contains("authorization: bearer sk-test-key"));
    assert!(got.head.contains("x-openrouter-metadata: enabled"));
    assert_eq!(got.body, serialize(&req, &cfg()));
}

#[tokio::test]
async fn http_529_then_200_retries_to_ok() {
    let (url, _seen) = serve(vec![http("529 Overloaded", "", "{}"), sse(RECORDED)]).await;
    let p = client(&url);
    let req = request(vec![user("hi")]);
    assert_eq!(p.call(&req, Seq(1), 1).await.unwrap_err().class(), ErrorClass::UpstreamDown);
    assert!(p.call(&req, Seq(1), 1).await.is_ok());
}

#[tokio::test]
async fn http_400_is_rejected_with_its_body() {
    let (url, _seen) = serve(vec![http("400 Bad Request", "", r#"{"error":"bad block"}"#)]).await;
    let err = client(&url).call(&request(vec![]), Seq(1), 1).await.unwrap_err();
    assert_eq!(err.class(), ErrorClass::Rejected);
    assert!(err.to_string().contains("bad block"));
}

#[tokio::test]
async fn retry_after_sets_the_next_wait() {
    let (url, _seen) = serve(vec![http("429 Too Many Requests", "retry-after: 7\r\n", "")]).await;
    let err = client(&url).call(&request(vec![]), Seq(1), 1).await.unwrap_err();
    assert!(
        matches!(err, ProviderError::UpstreamDown { status: 429, retry_after: Some(d), .. } if d == Duration::from_secs(7))
    );
}

#[tokio::test]
async fn a_response_from_another_upstream_is_an_upstream_error() {
    let other = RECORDED.replace("\"provider\":\"Amazon Bedrock\"", "\"provider\":\"Google\"");
    let (url, _seen) = serve(vec![sse(&other)]).await;
    let err = client(&url).call(&request(vec![]), Seq(1), 1).await.unwrap_err();
    assert_eq!(err.class(), ErrorClass::UpstreamFails);
    assert!(err.to_string().contains("Google"));
}

#[tokio::test]
async fn a_call_with_no_answer_past_total_timeout_is_its_own_class() {
    let url = hang().await;
    let total = Duration::from_millis(150);
    let settings = ProviderConfig { base_url: url, total_timeout: total, ..cfg() };
    let p = OpenRouter::new(settings, None).unwrap();
    let err = p.call(&request(vec![]), Seq(1), 1).await.unwrap_err();
    assert_eq!(err.code(), "total_timeout");
    assert_eq!(err.class(), ErrorClass::UpstreamFails);
    assert!(
        matches!(&err, ProviderError::TotalTimeout { phase: TimeoutPhase::NoResponse, .. }),
        "{err}"
    );
}

#[tokio::test]
async fn a_broken_stream_or_no_server_is_transport() {
    let cut = &RECORDED[..RECORDED.len() / 2];
    let broken = format!(
        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{cut}",
        RECORDED.len()
    )
    .into_bytes();
    let (url, _seen) = serve(vec![broken, sse(cut)]).await;
    let p = client(&url);
    assert_eq!(p.call(&request(vec![]), Seq(1), 1).await.unwrap_err().code(), "transport");
    assert_eq!(p.call(&request(vec![]), Seq(1), 1).await.unwrap_err().code(), "transport");
    let dead = format!("http://127.0.0.1:{}", crate::testing::unused_port());
    assert_eq!(
        client(&dead).call(&request(vec![]), Seq(1), 1).await.unwrap_err().code(),
        "transport"
    );
}

/// A request and stream that both mention `root`.
fn rooted(root: &Path) -> (Request, String) {
    let path = root.join("notes.md").display().to_string();
    let req = request(vec![user(&format!("read {path}"))]);
    let stream = RECORDED.replace("/etc/hosts", &path);
    (req, stream)
}

#[tokio::test]
async fn a_recording_replays_in_another_temp_directory() {
    let fixtures = tempfile::tempdir().unwrap();
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (req, stream) = rooted(first.path());
    let (url, _seen) =
        serve(vec![http("503 Service Unavailable", "", ""), sse(&stream), sse(&stream)]).await;
    let rec = Record::new(client(&url), fixtures.path(), first.path());
    assert!(rec.call(&req, Seq(4), 1).await.is_err());
    let recorded = rec.call(&req, Seq(4), 1).await.unwrap();
    rec.call(&req, Seq(9), 1).await.unwrap();
    let names: Vec<String> = std::fs::read_dir(fixtures.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names.len(), 4, "a retry keeps its step number: {names:?}");
    let text = std::fs::read_to_string(fixtures.path().join("1.request.json")).unwrap();
    assert!(text.contains("$ROOT/notes.md") && !text.contains("sk-test-key"));

    let (req2, _) = rooted(second.path());
    let replay = Replay::new(cfg(), fixtures.path(), second.path());
    let r = replay.call(&req2, Seq(40), 1).await.unwrap();
    let want = second.path().join("notes.md").display().to_string();
    assert_eq!(r.content[2]["input"], json!({"path": want}));
    assert_eq!(r.content[0]["signature"], recorded.content[0]["signature"]);
    assert_eq!(
        (r.usage, r.stop_reason, r.upstream),
        (recorded.usage, recorded.stop_reason, recorded.upstream)
    );
    assert!(replay.call(&req2, Seq(41), 1).await.is_ok());
}

fn replay_dir(body: &[u8]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("1.request.json"), body).unwrap();
    std::fs::write(dir.path().join("1.response.sse"), RECORDED).unwrap();
    dir
}

#[tokio::test]
#[should_panic(expected = "+ ")]
async fn replay_fails_with_a_diff_on_one_changed_byte() {
    let dir = replay_dir(&serialize(&request(vec![user("hello")]), &cfg()));
    let _ = Replay::new(cfg(), dir.path(), Path::new("/nowhere"))
        .call(&request(vec![user("hellp")]), Seq(1), 1)
        .await;
}

#[tokio::test]
#[should_panic(expected = "differ only in formatting")]
async fn replay_reports_a_formatting_only_difference() {
    let pretty = serde_json::to_vec_pretty(
        &serde_json::from_slice::<Json>(&serialize(&request(vec![]), &cfg())).unwrap(),
    )
    .unwrap();
    let dir = replay_dir(&pretty);
    let _ = Replay::new(cfg(), dir.path(), Path::new("/nowhere"))
        .call(&request(vec![]), Seq(1), 1)
        .await;
}

#[tokio::test]
#[should_panic(expected = "no recording for model step 1")]
async fn replay_without_a_recording_fails_the_test() {
    let dir = tempfile::tempdir().unwrap();
    let _ = Replay::new(cfg(), dir.path(), dir.path()).call(&request(vec![]), Seq(1), 1).await;
}

/// `req` with another identity text, as an edit of the definition gives.
fn edited(mut req: Request) -> Request {
    req.system.blocks[0] = "You are pm.\nEdited: \"w<n>\" is now a seed id.".into();
    req
}

#[tokio::test]
async fn replay_continues_when_only_the_definition_text_differs() {
    let recorded = request(vec![user("hello")]);
    let dir = replay_dir(&serialize(&recorded, &cfg()));
    let replay = Replay::new(cfg(), dir.path(), Path::new("/nowhere"));
    let r = replay.call(&edited(recorded), Seq(1), 1).await;
    assert!(r.is_ok(), "a definition edit alone replays: {r:?}");
}

#[tokio::test]
#[should_panic(expected = "the request differs")]
async fn replay_still_fails_when_the_state_differs_too() {
    let recorded = request(vec![user("hello")]);
    let dir = replay_dir(&serialize(&recorded, &cfg()));
    let mut live = edited(recorded);
    live.system.blocks[1] = "## Work\n".into();
    let _ = Replay::new(cfg(), dir.path(), Path::new("/nowhere")).call(&live, Seq(1), 1).await;
}

#[tokio::test]
#[should_panic(expected = "the request differs")]
async fn replay_still_fails_when_a_message_differs_too() {
    let dir = replay_dir(&serialize(&request(vec![user("hello")]), &cfg()));
    let live = edited(request(vec![user("hellp")]));
    let _ = Replay::new(cfg(), dir.path(), Path::new("/nowhere")).call(&live, Seq(1), 1).await;
}
