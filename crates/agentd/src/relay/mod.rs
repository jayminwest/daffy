//! `agentd git-relay` (`agentd/git.md`, "Relay"): the loopback relay that
//! lets the tool user's git reach the `github` integration. The core's
//! [`relay::allowed`] decides which requests pass; this module owns the IO:
//! the listener, the upstream request with its own `Host`, the header
//! allowlists, the streamed bodies, the bounds on connections and bodies,
//! and the journal line.

mod body;
mod limit;
#[cfg(test)]
mod tests;

use std::io::Write;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use daffy_core::hooks::Sink;
use daffy_core::{relay, source_chain};
use tokio::net::TcpListener;
use tokio::time::Instant;

use self::body::{Download, Journal, Upload, buffer};
use self::limit::Limited;
use crate::exit;
use crate::machine_auth::{self, MachineSigner};

/// The body of the `403` for a request the relay does not forward.
pub const REFUSED: &str = "daffy git relay: only git clone, fetch and push go through. For the GitHub API use codemode and the github tools (search_tools \"github\").\n";

/// How long the relay waits for a TCP and TLS connection to the upstream.
const CONNECT: Duration = Duration::from_secs(10);

/// The most connections git may hold open to the relay at once. One more
/// waits until one closes. git opens one or two per clone, fetch or push.
const CONNECTIONS: usize = 32;

/// How long a connection, git's or the upstream's, may wait with no byte
/// either way before the relay closes it. Generous: the upstream may think
/// a while over a large push before it answers.
const IDLE: Duration = Duration::from_secs(600);

/// The largest request body the relay forwards, 2 GiB: GitHub's own limit
/// on a push. A larger one gets `413`. The response body has no cap: it
/// comes from the upstream, and [`IDLE`] bounds a stalled one.
const UPLOAD: u64 = 2 << 30;

/// A relay to one upstream.
pub struct Relay {
    /// The upstream's base URL: its origin and optional path prefix
    /// (`https://github.int.exe.xyz` or `https://example.invalid/v1/git`),
    /// no `/` at the end.
    upstream: String,
    /// The agent's name (the VM's), for the hint of an upstream 403 or 404.
    agent: String,
    http: reqwest::Client,
    journal: Sink,
    /// [`CONNECTIONS`], [`IDLE`] and [`UPLOAD`]; a test lowers them.
    connections: usize,
    idle: Duration,
    upload: u64,
    /// Signs upstream requests when `--machine-key` is set.
    signer: Option<MachineSigner>,
}

impl Relay {
    /// A relay to `upstream`, an `http` or `https` URL with a host and an
    /// optional path prefix. Each request's journal line goes to `journal`.
    ///
    /// # Errors
    ///
    /// The error and its hint, for a `upstream` that is not such a URL or a
    /// client that cannot be built.
    pub fn new(upstream: &str, agent: &str, journal: Sink) -> Result<Self, String> {
        let hint = "hint: give the integration host and an optional path prefix, for example \
                    https://github.int.exe.xyz or https://example.invalid/v1/git";
        let url = reqwest::Url::parse(upstream)
            .map_err(|e| format!("--upstream {upstream}: not a URL: {e}\n{hint}"))?;
        // `Url::parse` folds `.` and `..` segments away, so check the path as
        // written; a backslash could become a `/` too.
        let raw = raw_path(upstream);
        let plain = url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && !upstream.contains('\\')
            && !raw.split('/').any(|seg| matches!(seg, "." | ".."));
        if !matches!(url.scheme(), "http" | "https") || url.host().is_none() || !plain {
            return Err(format!(
                "--upstream {upstream}: not an http(s) URL with a host and an optional path \
                 prefix, with no user, query, fragment, backslash or `.`/`..` segment\n{hint}"
            ));
        }
        // No redirect: a `Location` must not send a request to another host
        // (invariant 2). No proxy from the environment. No `read_timeout`:
        // reqwest makes it one deadline for the request body and the wait
        // for the answer together, so it would cut a slow push while its
        // bytes still move. `relay::silent` bounds the silence of both
        // instead (daffy-e0659f).
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(CONNECT)
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {e}\nhint: check the TLS roots"))?;
        let prefix = url.path().trim_end_matches('/');
        let upstream = format!("{}{prefix}", url.origin().ascii_serialization());
        Ok(Self {
            upstream,
            agent: agent.to_owned(),
            http,
            journal,
            connections: CONNECTIONS,
            idle: IDLE,
            upload: UPLOAD,
            signer: None,
        })
    }

    /// Signs upstream requests with `signer` when set; `None` keeps them
    /// unsigned.
    #[must_use]
    pub fn with_signer(mut self, signer: Option<MachineSigner>) -> Self {
        self.signer = signer;
        self
    }
}

/// `agentd git-relay --listen <addr> --upstream <url>`: serves until the
/// process is stopped. Returns only on an error.
pub(crate) fn run(
    listen: SocketAddr,
    upstream: &str,
    signer: Option<MachineSigner>,
    err: &mut dyn Write,
) -> u8 {
    // Invariant 1: nothing off the VM can use the relay.
    if !listen.ip().is_loopback() {
        let _ = writeln!(
            err,
            "agentd: git-relay: --listen {listen} is not a loopback address\nhint: listen on 127.0.0.1:<port>"
        );
        return exit::USAGE;
    }
    let agent = nix::unistd::gethostname()
        .map_or_else(|_| "<agent>".to_owned(), |h| h.to_string_lossy().into_owned());
    let relay = match Relay::new(upstream, &agent, crate::stderr::sink()) {
        Ok(r) => r.with_signer(signer),
        Err(e) => {
            let _ = writeln!(err, "agentd: git-relay: {e}");
            return exit::USAGE;
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            let _ = writeln!(err, "agentd: git-relay: cannot start the tokio runtime: {e}");
            return exit::ERROR;
        }
    };
    let served = runtime.block_on(async {
        let listener = TcpListener::bind(listen).await.map_err(|e| {
            format!("cannot listen on {listen}: {e}\nhint: is another git-relay on that port? (daffy.git.port)")
        })?;
        serve(listener, relay).await.map_err(|e| format!("the listener failed: {e}"))
    });
    match served {
        Ok(()) => exit::OK,
        Err(e) => {
            let _ = writeln!(err, "agentd: git-relay: {e}");
            exit::ERROR
        }
    }
}

/// Serves `relay` on `listener` until the listener fails, at most
/// [`CONNECTIONS`] connections at once, each closed after [`IDLE`] with no
/// byte either way.
///
/// # Errors
///
/// The listener's error.
pub async fn serve(listener: TcpListener, relay: Relay) -> std::io::Result<()> {
    let listener = Limited::new(listener, relay.connections, relay.idle);
    let app = Router::new().fallback(handle).with_state(Arc::new(relay));
    axum::serve(listener, app).await
}

/// One request: refused (`403`), too large (`413`), forwarded, or `502`
/// when the upstream cannot be reached or goes silent for [`IDLE`]
/// (daffy-e0659f).
async fn handle(State(relay): State<Arc<Relay>>, req: Request) -> Response {
    let started = Instant::now();
    let (parts, body) = req.into_parts();
    let (method, path, query) = (parts.method.as_str(), parts.uri.path(), parts.uri.query());
    let Some(forward) = relay::allowed(method, path, query) else {
        // A refused request has no repo or service: its path stands in.
        let journal = Journal::new(&relay.journal, format!("{method} {path} -"), started);
        journal.write(StatusCode::FORBIDDEN, 0, "");
        return text(StatusCode::FORBIDDEN, REFUSED.to_owned());
    };
    let head = format!("{method} {} {}", forward.repo, forward.service.name());
    let journal = Journal::new(&relay.journal, head, started);
    if declared(&parts.headers).is_some_and(|len| len > relay.upload) {
        return too_large(&relay, &journal);
    }
    let idle = relay.idle;
    let resp = match send_upstream(&relay, &parts, body, &journal).await {
        Ok(resp) => resp,
        Err(resp) => return *resp,
    };
    let status = resp.status();
    let mut back = HeaderMap::new();
    for name in relay::RESPONSE_HEADERS {
        for value in resp.headers().get_all(name) {
            back.append(name, value.clone());
        }
    }
    let hint = if matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) {
        hint(forward.repo, &relay.agent)
    } else {
        String::new()
    };
    let download = Download::new(reqwest::Body::from(resp), journal, status, hint, idle);
    (status, back, Body::new(download)).into_response()
}

/// Forwards git's request to the upstream, signed when a machine key is
/// configured, bounded by [`Relay::upload`] and [`Relay::idle`]. A signed
/// request buffers the body up to the cap: the signature covers its exact
/// bytes.
async fn send_upstream(
    relay: &Relay,
    parts: &Parts,
    body: Body,
    journal: &Journal,
) -> Result<reqwest::Response, Box<Response>> {
    let moved = relay::Progress::default();
    let idle = relay.idle;
    let url = outbound_url(relay, parts);
    let sent = match relay.signer.as_ref() {
        Some(signer) => {
            let bytes = match buffer(body, &journal.up(), relay.upload, &moved).await {
                Ok(Some(bytes)) => bytes,
                Ok(None) => return Err(Box::new(too_large(relay, journal))),
                Err(e) => return Err(Box::new(unreachable(relay, journal, &source_chain(&e)))),
            };
            let req = outbound(relay, parts, &url);
            let req = match machine_auth::sign(Some(signer), req, &parts.method, &url, &bytes) {
                Ok(req) => req,
                Err(e) => return Err(Box::new(sign_failed(journal, &e.to_string()))),
            };
            req.body(bytes).send()
        }
        None => {
            let upload = Upload::new(body, journal.up(), relay.upload, moved.clone());
            outbound(relay, parts, &url).body(reqwest::Body::wrap(upload)).send()
        }
    };
    match relay::silent(sent, &moved, idle).await {
        Ok(Ok(r)) => Ok(r),
        // The upload stopped at the cap.
        Ok(Err(_)) if journal.sent() > relay.upload => Err(Box::new(too_large(relay, journal))),
        Ok(Err(e)) => Err(Box::new(unreachable(relay, journal, &source_chain(&e)))),
        Err(why) => Err(Box::new(unreachable(relay, journal, &why))),
    }
}

/// The upstream URL for git's request: its path and query under the
/// upstream's base URL.
fn outbound_url(relay: &Relay, parts: &Parts) -> String {
    let mut url = format!("{}{}", relay.upstream, parts.uri.path());
    if let Some(q) = parts.uri.query() {
        url.push('?');
        url.push_str(q);
    }
    url
}

/// The upstream request for git's: its method and the allowed headers
/// only. `Host` comes from `url`, never from the client (invariant 2).
fn outbound(relay: &Relay, parts: &Parts, url: &str) -> reqwest::RequestBuilder {
    let mut req = relay.http.request(parts.method.clone(), url);
    for name in relay::REQUEST_HEADERS {
        for value in parts.headers.get_all(name) {
            req = req.header(name, value);
        }
    }
    req
}

/// The `500` when a request cannot be signed (the nonce source failed).
fn sign_failed(journal: &Journal, why: &str) -> Response {
    journal.write(StatusCode::INTERNAL_SERVER_ERROR, 0, &format!(" error: sign: {why}"));
    let body = format!("daffy git relay: cannot sign the request: {why}\n");
    text(StatusCode::INTERNAL_SERVER_ERROR, body)
}

/// The path `upstream` spells out, before `Url::parse` folds `.` and `..`
/// segments away.
fn raw_path(upstream: &str) -> &str {
    let Some((_, rest)) = upstream.split_once("://") else { return "" };
    let authority_and_path = rest.split(['?', '#']).next().unwrap_or(rest);
    authority_and_path.split_once('/').map_or("", |(_, path)| path)
}

/// The request body's `Content-Length`, if it has one.
fn declared(headers: &HeaderMap) -> Option<u64> {
    headers.get(header::CONTENT_LENGTH)?.to_str().ok()?.parse().ok()
}

/// The `413` for a request body over the cap ([`UPLOAD`]), declared or sent.
fn too_large(relay: &Relay, journal: &Journal) -> Response {
    let cap = relay.upload;
    journal.write(StatusCode::PAYLOAD_TOO_LARGE, 0, &format!(" error: body over {cap} bytes"));
    let body = format!("daffy git relay: a request body is at most {cap} bytes\n");
    text(StatusCode::PAYLOAD_TOO_LARGE, body)
}

/// The `502` when the upstream gave no answer, or went silent for [`IDLE`]
/// (daffy-e0659f).
fn unreachable(relay: &Relay, journal: &Journal, why: &str) -> Response {
    journal.write(StatusCode::BAD_GATEWAY, 0, &format!(" error: {why}"));
    let body = format!("daffy git relay: {} unreachable: {why}\n", relay.upstream);
    text(StatusCode::BAD_GATEWAY, body)
}

/// The journal line's tail for an upstream `403` or `404`: no integration
/// on the VM covers the repo, or the one that does is read-only.
fn hint(repo: &str, agent: &str) -> String {
    format!(
        " hint: attach a github integration for {repo}: ssh exe.dev integrations add github --name github-{agent} --repository {repo} --attach vm:{agent}"
    )
}

fn text(status: StatusCode, body: String) -> Response {
    (status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
}
