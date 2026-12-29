//! A fake MCP server over Streamable HTTP: sessions by `Mcp-Session-Id`,
//! `tools/list` in pages, `tools/call` answered as JSON or as SSE with a
//! notification and a ping before the answer, a DELETE that ends a
//! session, and knobs for the failures the client must tell apart.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Value, json};

/// One request as the server saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Seen {
    pub method: String,
    pub session: Option<String>,
    pub version: Option<String>,
}

pub(crate) struct Knobs {
    /// Answers as `text/event-stream`, else JSON.
    pub sse: bool,
    /// The status of a request in a session it does not know.
    pub stale: StatusCode,
    /// Gives no session id.
    pub stateless: bool,
    pub tools: Vec<Value>,
    pub page_size: usize,
    /// Each tool's result; any other tool echoes its name and args.
    pub results: HashMap<String, Value>,
    /// `tools/call` answers this HTTP status.
    pub fail_calls: Option<StatusCode>,
    /// `tools/call`'s stream ends with no answer.
    pub no_answer: bool,
    /// Every request answers this HTTP status.
    pub fail_all: Option<StatusCode>,
    /// The body of such an answer; `down` if `None`.
    pub fail_body: Option<String>,
    /// `Some`: a request with another `Authorization` than `Bearer <it>`
    /// gets 401, its body echoing the header it had.
    pub bearer: Option<String>,
}

#[derive(Default)]
struct Inner {
    sessions: u32,
    live: HashSet<String>,
    seen: Vec<Seen>,
    /// `(method, x-daffy-agent, idempotency-key)` of each POST.
    origins: Vec<(String, Option<String>, Option<String>)>,
    /// `(method, authorization)` of each request, the DELETE too.
    auths: Vec<(String, Option<String>)>,
}

#[derive(Clone)]
pub(crate) struct Server {
    pub url: String,
    knobs: Arc<Mutex<Knobs>>,
    inner: Arc<Mutex<Inner>>,
}

pub(crate) fn tool(name: &str) -> Value {
    json!({"name": name, "description": format!("The {name} tool."), "inputSchema": {"type": "object"}})
}

impl Server {
    /// A server with tools `a` to `e`, two per page, SSE answers, and
    /// GitHub's 400 to a session it does not know.
    pub(crate) async fn start() -> Self {
        let knobs = Knobs {
            sse: true,
            stale: StatusCode::BAD_REQUEST,
            stateless: false,
            tools: ["a", "b", "c", "d", "e"].map(tool).to_vec(),
            page_size: 2,
            results: HashMap::new(),
            fail_calls: None,
            no_answer: false,
            fail_all: None,
            fail_body: None,
            bearer: None,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp/", listener.local_addr().unwrap());
        let server = Self { url, knobs: Arc::new(Mutex::new(knobs)), inner: Arc::default() };
        let app = Router::new().route("/mcp/", post(handle).delete(end)).with_state(server.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        server
    }

    pub(crate) fn knobs(&self) -> MutexGuard<'_, Knobs> {
        self.knobs.lock().unwrap()
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }

    /// Forgets every session, as a server restart does.
    pub(crate) fn expire(&self) {
        self.inner().live.clear();
    }

    /// Every request so far, and none after.
    pub(crate) fn seen(&self) -> Vec<Seen> {
        std::mem::take(&mut self.inner().seen)
    }

    /// `(method, x-daffy-agent, idempotency-key)` of every POST so far,
    /// and none after.
    pub(crate) fn origins(&self) -> Vec<(String, Option<String>, Option<String>)> {
        std::mem::take(&mut self.inner().origins)
    }

    /// `(method, authorization)` of every request so far, and none after.
    pub(crate) fn auths(&self) -> Vec<(String, Option<String>)> {
        std::mem::take(&mut self.inner().auths)
    }

    /// The methods of [`Server::seen`].
    pub(crate) fn methods(&self) -> Vec<String> {
        self.seen().into_iter().map(|s| s.method).collect()
    }
}

/// A DELETE: the session ends. Seen as method `DELETE`.
async fn end(State(s): State<Server>, headers: HeaderMap) -> StatusCode {
    let get = |h: &str| headers.get(h).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let session = get("mcp-session-id");
    let seen = Seen {
        method: "DELETE".into(),
        session: session.clone(),
        version: get("mcp-protocol-version"),
    };
    let mut inner = s.inner();
    inner.seen.push(seen);
    inner.auths.push(("DELETE".into(), get("authorization")));
    if session.is_some_and(|sid| inner.live.remove(&sid)) {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}

/// The 401 of a request without the bearer the knobs want, echoing the
/// `Authorization` it had, as a careless server might.
fn unauthorized(k: &Knobs, auth: Option<&str>) -> Option<Response> {
    let want = format!("Bearer {}", k.bearer.as_deref()?);
    (auth != Some(want.as_str())).then(|| {
        let text = format!("bad credentials: {}", auth.unwrap_or("none"));
        (StatusCode::UNAUTHORIZED, text).into_response()
    })
}

async fn handle(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Response {
    let msg: Value = serde_json::from_slice(&body).unwrap();
    let method = msg["method"].as_str().unwrap().to_owned();
    let get = |h: &str| headers.get(h).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let session = get("mcp-session-id");
    let seen = Seen {
        method: method.clone(),
        session: session.clone(),
        version: get("mcp-protocol-version"),
    };
    let origin = (method.clone(), get("x-daffy-agent"), get("idempotency-key"));
    s.inner().seen.push(seen);
    s.inner().origins.push(origin);
    s.inner().auths.push((method.clone(), get("authorization")));
    let k = s.knobs();
    if let Some(refused) = unauthorized(&k, get("authorization").as_deref()) {
        return refused;
    }
    if let Some(status) = k.fail_all {
        let body = k.fail_body.clone().unwrap_or_else(|| "down".into());
        return (status, body).into_response();
    }
    if method == "initialize" {
        let sid = (!k.stateless).then(|| {
            let mut inner = s.inner();
            inner.sessions += 1;
            let sid = format!("s{}", inner.sessions);
            inner.live.insert(sid.clone());
            sid
        });
        let result = json!({"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "fake", "version": "1"}});
        let mut res = answer(k.sse, &msg["id"], &json!({"result": result}), true);
        if let Some(sid) = sid {
            res.headers_mut().insert("mcp-session-id", sid.parse().unwrap());
        }
        return res;
    }
    if !k.stateless && !session.is_some_and(|sid| s.inner().live.contains(&sid)) {
        return (k.stale, "unknown session").into_response();
    }
    match method.as_str() {
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            let from: usize = msg["params"]["cursor"].as_str().map_or(0, |c| c.parse().unwrap());
            let to = (from + k.page_size).min(k.tools.len());
            let mut result = json!({"tools": k.tools[from..to]});
            if to < k.tools.len() {
                result["nextCursor"] = json!(to.to_string());
            }
            answer(k.sse, &msg["id"], &json!({"result": result}), true)
        }
        "tools/call" => {
            if let Some(status) = k.fail_calls {
                return (status, "upstream failed").into_response();
            }
            let name = msg["params"]["name"].as_str().unwrap();
            if name == "missing" {
                let error = json!({"code": -32602, "message": "Unknown tool: missing"});
                return answer(k.sse, &msg["id"], &json!({"error": error}), true);
            }
            let text = format!("{name} {}", msg["params"]["arguments"]);
            let echo = json!({"content": [{"type": "text", "text": text}]});
            let result = k.results.get(name).cloned().unwrap_or(echo);
            answer(k.sse, &msg["id"], &json!({"result": result}), !k.no_answer)
        }
        _ => StatusCode::NOT_IMPLEMENTED.into_response(),
    }
}

/// The answer `part` (`result` or `error`) to request `id`; as SSE, after
/// a ping and a progress notification, and left out unless `answered`.
fn answer(sse: bool, id: &Value, part: &Value, answered: bool) -> Response {
    let mut message = json!({"jsonrpc": "2.0", "id": id});
    message.as_object_mut().unwrap().extend(part.as_object().unwrap().clone());
    if !sse {
        let json = [(header::CONTENT_TYPE, "application/json")];
        return (json, message.to_string()).into_response();
    }
    let note =
        json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progress": 1}});
    let event = |data: &Value| format!("event: message\ndata: {data}\n\n");
    let mut body = format!(": ping\n\n{}", event(&note));
    if answered {
        body += &event(&message);
    }
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}
