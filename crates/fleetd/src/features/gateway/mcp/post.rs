//! One POST to an MCP endpoint and the answer to its request, from a JSON
//! body or a `text/event-stream` read until that answer arrives.

use daffy_core::fleet::gateway::mcp::{self, ACCEPT, SESSION, Sse, VERSION};
use reqwest::StatusCode;
use reqwest::header::{ACCEPT as ACCEPT_HEADER, CONTENT_TYPE};
use serde_json::Value;

/// The session a POST belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Session {
    /// `Mcp-Session-Id`; `None` for a server that keeps none.
    pub id: Option<String>,
    /// The protocol version `initialize` agreed on.
    pub version: String,
}

/// Why a POST has no answer.
#[derive(Debug)]
pub(super) enum Fail {
    /// The request never left: a connect failure.
    NotSent(String),
    /// It may have reached the server: an HTTP error, a broken stream.
    Unknown(String),
}

impl Fail {
    pub(super) fn text(self) -> String {
        match self {
            Self::NotSent(t) | Self::Unknown(t) => t,
        }
    }
}

/// What came back.
pub(super) enum Posted {
    /// The answer to the request (`Ok(Null)` for a notification), with the
    /// response's session id.
    Answer(Result<Value, String>, Option<String>),
    /// 404 or 400 to the session id: the session is gone.
    Stale,
}

/// Characters of an error body kept in the error text, once its secrets
/// are redacted.
const BODY_TEXT: usize = 200;

/// `text` with `bearer`, if any, replaced by `<redacted>`: a body may echo
/// the request, so it is redacted before it is cut, and a token that
/// straddles the cut leaves no prefix.
fn redacted(mut text: String, bearer: Option<&str>) -> String {
    if let Some(b) = bearer {
        text = crate::github_app::redact(&text, &[b]);
    }
    text
}

/// POSTs `body` with `headers` to `url` in `session`, with `bearer` as
/// `Authorization: Bearer` if any; `id` is its request id, `None` for a
/// notification.
pub(super) async fn post(
    http: &reqwest::Client,
    url: &str,
    bearer: Option<&str>,
    session: Option<&Session>,
    headers: &[(&str, &str)],
    body: &Value,
    id: Option<u64>,
) -> Result<Posted, Fail> {
    let mut req = http
        .post(url)
        .header(ACCEPT_HEADER, ACCEPT)
        .header(CONTENT_TYPE, "application/json")
        .body(body.to_string());
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    if let Some(b) = bearer {
        req = req.bearer_auth(b);
    }
    if let Some(s) = session {
        req = req.header(VERSION, &s.version);
        if let Some(sid) = &s.id {
            req = req.header(SESSION, sid);
        }
    }
    let res = req.send().await.map_err(|e| {
        let text = format!("{url}: {e}");
        if e.is_connect() || e.is_builder() { Fail::NotSent(text) } else { Fail::Unknown(text) }
    })?;
    let status = res.status();
    let has_id = session.is_some_and(|s| s.id.is_some());
    if has_id && matches!(status, StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST) {
        return Ok(Posted::Stale);
    }
    if !status.is_success() {
        let text = redacted(res.text().await.unwrap_or_default(), bearer);
        let text: String = text.chars().take(BODY_TEXT).collect();
        return Err(Fail::Unknown(format!("{url}: HTTP {status}: {}", text.trim())));
    }
    let sid = res.headers().get(SESSION).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let Some(id) = id else {
        return Ok(Posted::Answer(Ok(Value::Null), sid));
    };
    let sse = res
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.starts_with("text/event-stream"));
    let answer = if sse { from_stream(res, id).await } else { from_body(res, id).await };
    answer.map(|a| Posted::Answer(a, sid)).map_err(|why| Fail::Unknown(format!("{url}: {why}")))
}

/// The answer in a JSON body.
async fn from_body(res: reqwest::Response, id: u64) -> Result<Result<Value, String>, String> {
    let bytes = res.bytes().await.map_err(|e| format!("broken body: {e}"))?;
    let message: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("the answer is not JSON: {e}"))?;
    mcp::answer(&message, id).ok_or_else(|| format!("no answer to request {id}"))
}

/// The answer among the events of a stream, read until it arrives.
async fn from_stream(mut res: reqwest::Response, id: u64) -> Result<Result<Value, String>, String> {
    let mut sse = Sse::default();
    loop {
        let Some(chunk) = res.chunk().await.map_err(|e| format!("broken stream: {e}"))? else {
            return Err(format!("the stream ended with no answer to request {id}"));
        };
        for data in sse.push(&chunk) {
            let found = serde_json::from_str(&data).ok().and_then(|m: Value| mcp::answer(&m, id));
            if let Some(answer) = found {
                return Ok(answer);
            }
        }
    }
}
