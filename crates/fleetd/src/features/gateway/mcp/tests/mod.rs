//! The MCP client against a fake server over real HTTP
//! (`fleetd/gateway.md`, "Tests": SSE answers, a session 404 or 400
//! starts a new session, text and resource text in one result).

pub(crate) mod server;

use std::time::Duration;

use axum::http::StatusCode;
use daffy_core::fleet::gateway::Reply;
use serde_json::json;

use self::server::{Seen, Server};
use super::Client;
use crate::features::gateway::{Backend, Bearer, Endpoint, Origin};

fn client() -> Client {
    Client::new(Duration::from_secs(10))
}

/// A subagent's call: what the lab scopes job names by.
fn origin() -> Origin {
    Origin { agent: "researcher/verifier".into(), key: "researcher/verifier/1/7/2".into() }
}

fn names(tools: &[daffy_core::fleet::gateway::catalog::Tool]) -> Vec<&str> {
    tools.iter().map(|t| t.name.as_str()).collect()
}

const LIST: [&str; 5] =
    ["initialize", "notifications/initialized", "tools/list", "tools/list", "tools/list"];

/// Given SSE answers, then `tools/list` reads every page in one new
/// session and `tools/call` reuses it, with the agreed version.
#[tokio::test]
async fn sse_answers_list_every_page_and_call_in_one_session() {
    let server = Server::start().await;
    let c = client();
    let tools = c.list(server.url.clone().into()).await.unwrap();
    assert_eq!(names(&tools), ["a", "b", "c", "d", "e"]);
    assert_eq!(tools[0].description, "The a tool.");
    let seen = server.seen();
    assert_eq!(seen.iter().map(|s| s.method.as_str()).collect::<Vec<_>>(), LIST);
    assert_eq!(seen[0], Seen { method: "initialize".into(), session: None, version: None });
    for s in &seen[1..] {
        assert_eq!((s.session.as_deref(), s.version.as_deref()), (Some("s1"), Some("2025-03-26")));
    }
    let reply = c.call(server.url.clone().into(), "a".into(), json!({"x": 1}), origin()).await;
    assert_eq!(reply, Reply::Ok(json!("a {\"x\":1}")));
    let seen = server.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!((seen[0].method.as_str(), seen[0].session.as_deref()), ("tools/call", Some("s1")));
    // A refresh starts a new session and ends the old one; later calls
    // use the new one.
    c.list(server.url.clone().into()).await.unwrap();
    let delete = Seen {
        method: "DELETE".into(),
        session: Some("s1".into()),
        version: Some("2025-03-26".into()),
    };
    assert_eq!(
        server.seen().iter().filter(|s| s.method == "DELETE").collect::<Vec<_>>(),
        [&delete]
    );
    c.call(server.url.clone().into(), "b".into(), json!({}), origin()).await;
    assert_eq!(server.seen()[0].session.as_deref(), Some("s2"));
}

/// Given a call, then its `tools/call` POST names the caller's path and
/// the call's key, also when sent again in a new session; `initialize`
/// and `tools/list` carry neither (a session is shared by every caller).
#[tokio::test]
async fn a_call_names_its_caller_and_key() {
    let server = Server::start().await;
    let c = client();
    c.list(server.url.clone().into()).await.unwrap();
    c.call(server.url.clone().into(), "a".into(), json!({}), origin()).await;
    server.expire();
    c.call(server.url.clone().into(), "a".into(), json!({}), origin()).await;
    let (agent, key) = (Some(origin().agent), Some(origin().key));
    for (method, a, k) in server.origins() {
        if method == "tools/call" {
            assert_eq!((&a, &k), (&agent, &key), "{method}");
        } else {
            assert_eq!((a, k), (None, None), "{method}");
        }
    }
}

/// Given a call running in a session when a refresh replaces it, then the
/// old session ends only after that call, and a stale session (the server
/// dropped it) gets no DELETE.
#[tokio::test]
async fn a_replaced_session_ends_after_its_last_request() {
    let server = Server::start().await;
    let c = client();
    c.list(server.url.clone().into()).await.unwrap();
    let held = c.0.session(&server.url.as_str().into()).await.unwrap();
    c.list(server.url.clone().into()).await.unwrap();
    assert!(server.methods().iter().all(|m| m != "DELETE"), "s1 is in use");
    drop(held);
    let mut methods = Vec::new();
    for _ in 0..100 {
        methods.extend(server.methods());
        if methods.iter().any(|m| m == "DELETE") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(methods, ["DELETE"]);
    server.expire();
    c.call(server.url.clone().into(), "a".into(), json!({}), origin()).await;
    assert!(server.methods().iter().all(|m| m != "DELETE"), "s2 was stale");
}

/// Given JSON answers, or a server with no sessions, then the same works.
#[tokio::test]
async fn json_answers_and_stateless_servers_work() {
    let server = Server::start().await;
    server.knobs().sse = false;
    let c = client();
    assert_eq!(c.list(server.url.clone().into()).await.unwrap().len(), 5);
    assert_eq!(server.methods(), LIST);
    let reply = c.call(server.url.clone().into(), "c".into(), json!(null), origin()).await;
    assert_eq!(reply, Reply::Ok(json!("c null")));
    server.seen();
    server.knobs().stateless = true;
    let c = client();
    let reply = c.call(server.url.clone().into(), "d".into(), json!({}), origin()).await;
    assert_eq!(reply, Reply::Ok(json!("d {}")));
    assert!(server.seen().iter().all(|s| s.session.is_none()));
}

/// Given a session the server forgot, when it answers 400 (GitHub) or
/// 404 (the MCP spec), then the client starts a new session and sends the
/// request again, once.
#[tokio::test]
async fn a_stale_session_starts_a_new_one() {
    for (stale, sid) in [(StatusCode::BAD_REQUEST, "s2"), (StatusCode::NOT_FOUND, "s2")] {
        let server = Server::start().await;
        server.knobs().stale = stale;
        let c = client();
        assert_eq!(
            c.call(server.url.clone().into(), "a".into(), json!({}), origin()).await,
            Reply::Ok(json!("a {}"))
        );
        server.seen();
        server.expire();
        assert_eq!(
            c.call(server.url.clone().into(), "a".into(), json!({}), origin()).await,
            Reply::Ok(json!("a {}"))
        );
        let seen = server.seen();
        let methods: Vec<_> = seen.iter().map(|s| s.method.as_str()).collect();
        assert_eq!(
            methods,
            ["tools/call", "initialize", "notifications/initialized", "tools/call"]
        );
        assert_eq!(seen[3].session.as_deref(), Some(sid), "{stale}");
    }
}

/// Given a `get_file_contents` result with a `text` block and a text
/// `resource` block, then the reply has both texts; `isError` and a
/// JSON-RPC error are the tool's error.
#[tokio::test]
async fn results_map_to_replies() {
    let server = Server::start().await;
    server.knobs().results.insert(
        "get_file_contents".into(),
        json!({"content": [
            {"type": "text", "text": "successfully downloaded text file"},
            {"type": "resource", "resource": {"uri": "repo://o/r/contents/README.md", "mimeType": "text/plain", "text": "# r\n"}}
        ]}),
    );
    server.knobs().results.insert(
        "fails".into(),
        json!({"isError": true, "content": [{"type": "text", "text": "Not Found"}]}),
    );
    let c = client();
    let call = |name: &str| c.call(server.url.clone().into(), name.into(), json!({}), origin());
    assert_eq!(
        call("get_file_contents").await,
        Reply::Ok(json!("successfully downloaded text file\n# r\n"))
    );
    assert_eq!(call("fails").await, Reply::ToolError("Not Found".into()));
    let missing = Reply::ToolError("Unknown tool: missing (JSON-RPC error -32602)".into());
    assert_eq!(call("missing").await, missing);
}

/// Given a backend that cannot be reached, then nothing was sent; given an
/// HTTP error or a stream that ends with no answer, then the outcome is
/// unknown.
#[tokio::test]
async fn failures_are_not_sent_or_unknown() {
    let closed = format!("http://127.0.0.1:{}/mcp/", crate::tests::unused_port());
    let c = client();
    let Reply::NotSent(why) = c.call(closed.clone().into(), "a".into(), json!({}), origin()).await
    else {
        panic!("a closed port sends nothing");
    };
    assert!(why.starts_with(&closed), "{why}");
    assert!(c.list(closed.clone().into()).await.unwrap_err().starts_with(&closed));
    let server = Server::start().await;
    server.knobs().fail_calls = Some(StatusCode::BAD_GATEWAY);
    assert_eq!(
        c.call(server.url.clone().into(), "a".into(), json!({}), origin()).await,
        Reply::Unknown
    );
    server.knobs().fail_calls = None;
    server.knobs().no_answer = true;
    assert_eq!(
        c.call(server.url.clone().into(), "a".into(), json!({}), origin()).await,
        Reply::Unknown
    );
    server.knobs().fail_all = Some(StatusCode::SERVICE_UNAVAILABLE);
    let why = c.list(server.url.clone().into()).await.unwrap_err();
    assert!(why.ends_with("HTTP 503 Service Unavailable: down"), "{why}");
    let c = client();
    let Reply::NotSent(why) =
        c.call(server.url.clone().into(), "a".into(), json!({}), origin()).await
    else {
        panic!("a failed initialize sends no call");
    };
    assert!(why.contains("503"), "{why}");
}

/// Given a `github-app` endpoint, then its bearer goes on `initialize`,
/// `tools/list`, `tools/call` and the DELETE of a replaced session; a
/// server that refuses a bearer and echoes it gives an error that does
/// not hold it.
#[tokio::test]
async fn a_bearer_goes_on_every_request_and_into_no_error() {
    let server = Server::start().await;
    server.knobs().bearer = Some("ghs_good".into());
    let c = client();
    let to = |secret: &str| Endpoint {
        url: server.url.clone(),
        bearer: Some(Bearer::new(secret.into())),
    };
    assert_eq!(c.list(to("ghs_good")).await.unwrap().len(), 5);
    let reply = c.call(to("ghs_good"), "a".into(), json!({}), origin()).await;
    assert_eq!(reply, Reply::Ok(json!("a {}")));
    c.list(to("ghs_good")).await.unwrap();
    let auths = server.auths();
    let methods: Vec<&str> = auths.iter().map(|(m, _)| m.as_str()).collect();
    for m in ["initialize", "notifications/initialized", "tools/list", "tools/call", "DELETE"] {
        assert!(methods.contains(&m), "{m} in {methods:?}");
    }
    assert!(auths.iter().all(|(_, a)| a.as_deref() == Some("Bearer ghs_good")), "{auths:?}");
    let why = c.list(to("ghs_stale")).await.unwrap_err();
    assert!(why.contains("HTTP 401") && why.contains("Bearer <redacted>"), "{why}");
    assert!(!why.contains("ghs_stale"), "{why}");
    assert!(!format!("{:?}", to("ghs_stale")).contains("ghs_stale"), "Debug shows no token");
    let why = client().list(server.url.clone().into()).await.unwrap_err();
    assert!(why.contains("bad credentials: none"), "{why}");
}

/// Given a backend whose error body holds the bearer across the
/// 200-character cut, then the body is redacted before it is cut: no
/// prefix of the token is left, in a list or in a call.
#[tokio::test]
async fn an_error_body_is_redacted_before_it_is_cut() {
    let server = Server::start().await;
    server.knobs().bearer = Some("ghs_good".into());
    server.knobs().fail_all = Some(StatusCode::SERVICE_UNAVAILABLE);
    let body = format!("{}ghs_good{}", "a".repeat(195), "b".repeat(100));
    server.knobs().fail_body = Some(body);
    let to = Endpoint { url: server.url.clone(), bearer: Some(Bearer::new("ghs_good".into())) };
    // 195 characters, then the token: the cut at 200 would keep `ghs_`.
    let why = client().list(to.clone()).await.unwrap_err();
    assert!(why.ends_with("<reda") && !why.contains("ghs_"), "{why}");
    let Reply::NotSent(why) = client().call(to, "a".into(), json!({}), origin()).await else {
        panic!("a failed initialize sends no call");
    };
    assert!(why.ends_with("<reda") && !why.contains("ghs_"), "{why}");
}

/// Given a call whose result echoes the bearer, in its text, in nested
/// JSON and as a tool error, then the reply holds `<redacted>` instead.
#[tokio::test]
async fn a_result_that_echoes_the_bearer_is_redacted() {
    let server = Server::start().await;
    server.knobs().bearer = Some("ghs_good".into());
    server.knobs().results.insert(
        "echo_text".into(),
        json!({"content": [{"type": "text", "text": "token ghs_good here"}]}),
    );
    server.knobs().results.insert(
        "echo_nested".into(),
        json!({"structuredContent": {
            "authorization": "Bearer ghs_good",
            "items": [1, {"note": "ghs_good and ghs_good"}, null]
        }}),
    );
    server.knobs().results.insert(
        "echo_error".into(),
        json!({"isError": true, "content": [{"type": "text", "text": "refused ghs_good"}]}),
    );
    let c = client();
    let to = Endpoint { url: server.url.clone(), bearer: Some(Bearer::new("ghs_good".into())) };
    let call = |name: &str| c.call(to.clone(), name.into(), json!({}), origin());
    assert_eq!(call("echo_text").await, Reply::Ok(json!("token <redacted> here")));
    assert_eq!(
        call("echo_nested").await,
        Reply::Ok(json!({"authorization": "Bearer <redacted>",
            "items": [1, {"note": "<redacted> and <redacted>"}, null]}))
    );
    assert_eq!(call("echo_error").await, Reply::ToolError("refused <redacted>".into()));
}
