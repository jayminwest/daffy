//! `/v1/git/<owner>/<repo>.git/...` ("Path (option B)"): git's four smart
//! HTTP requests ([`relay::allowed`]), from the agent of the caller VM, for
//! a repo it has a live `git_grants` row of (a push only with `write`),
//! once the caller is in `agents` (else `404`) and neither the kill switch
//! nor a hold stops it (the gateway's [`gateway::gate`], `403`),
//! to `githubApp.gitUrl` with `Authorization: Basic x-access-token:<token>`.
//! The relay's header rules and bounds hold: only [`REQUEST_HEADERS`] go
//! up and [`RESPONSE_HEADERS`] come back, both bodies stream, a body over
//! [`UPLOAD`] is `413`, a stream silent for [`IDLE`] is cut (a slow push
//! goes on, `daffy-e0659f`), and each agent has at most [`CONNECTIONS`]
//! requests in flight (one more waits, and takes its slot before the
//! grant check, so a revoke during the wait refuses it). A push's ref
//! updates are read first (at most 64 KB, within [`COMMANDS_DEADLINE`])
//! for its `git_pushed` row; the bytes go on unchanged.
//!
//! Each request is one journal line: `git <agent> <method> <owner>/<repo>
//! <service> <status> <bytes up> <bytes down> <ms>[ error: <error>]`. No
//! line, row or answer holds the token.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use daffy_core::fleet::gateway;
use daffy_core::fleet::git::{self, Access, GitAccess, GrantRow, RefUpdate, receive_pack_commands};
use daffy_core::proxy::Stop;
use daffy_core::relay::{
    self, CONNECT, CONNECTIONS, IDLE, REQUEST_HEADERS, RESPONSE_HEADERS, Service, UPLOAD,
};
use daffy_core::source_chain;
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout};

use super::body::{Download, Journal, Push, Upload};
use crate::features::{definitions, github};
use crate::fleet::error_body;
use crate::github_app::{Scope, Token, Use};
use crate::http::Caller;
use crate::{Fleet, blocking};

/// The body of the `403` for a request that is not git's.
pub const REFUSED: &str = "daffy git proxy: only git clone, fetch and push go through.\n";

/// The `503` when fleetd has no App key: git cannot reach GitHub.
pub const NO_KEY: &str = "daffy: fleetd has no GitHub App key, so git cannot reach GitHub. \
                          The operator installs it at /etc/daffy/github-app.pem (alert \
                          github_app_no_key).\n";

/// A request fleetd answers itself: the status and the body git prints.
type Refusal = (StatusCode, String);

/// The route's state: the client to GitHub and each agent's slots.
pub(super) struct GitProxy {
    fleet: Fleet,
    http: reqwest::Client,
    slots: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl GitProxy {
    pub(super) fn new(fleet: &Fleet) -> Arc<Self> {
        // No redirect: a `Location` must not send the token to another host.
        // No `read_timeout`: reqwest makes it one deadline for the request
        // body and the wait for the answer together, so it would cut a slow
        // push while its bytes still move. [`relay::silent`] bounds the
        // silence of both instead (daffy-e0659f).
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(CONNECT)
            .build()
            .unwrap_or_default();
        Arc::new(Self { fleet: fleet.clone(), http, slots: Mutex::default() })
    }

    fn slots(&self, agent: &str) -> Arc<Semaphore> {
        let mut all = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let one =
            all.entry(agent.to_owned()).or_insert_with(|| Arc::new(Semaphore::new(CONNECTIONS)));
        one.clone()
    }
}

/// One request: refused (`403`), no token (`503`), too large (`413`), a
/// bad push (`400`), a stalled push (`408`), forwarded, or `502` when
/// GitHub cannot be reached or goes silent for [`IDLE`] (daffy-e0659f).
pub(super) async fn git(
    State(p): State<Arc<GitProxy>>,
    Caller(name): Caller,
    req: Request,
) -> Response {
    let started = Instant::now();
    let (parts, body) = req.into_parts();
    let agent = name.to_string();
    let path = upstream_path(parts.uri.path());
    let method = parts.method.as_str();
    if let Some(refused) = definitions::unknown(&p.fleet, &name).await {
        let journal = Journal::new(format!("git {agent} {method} {path} -"), started);
        journal.write(refused.status(), 0, "");
        return refused;
    }
    let Some(forward) = relay::allowed(method, path, parts.uri.query()) else {
        let journal = Journal::new(format!("git {agent} {method} {path} -"), started);
        journal.write(StatusCode::FORBIDDEN, 0, "");
        return text(StatusCode::FORBIDDEN, REFUSED.to_owned());
    };
    let (repo, service) = (forward.repo.to_owned(), forward.service);
    let journal = Journal::new(format!("git {agent} {method} {repo} {}", service.name()), started);
    // The agent's slot comes first (daffy-0ca177): everything below holds
    // at most [`CONNECTIONS`] requests of one agent, a stalled body
    // included. The gate and the grant are checked with the slot held, so
    // a revoke during the wait refuses this request (daffy-48110e).
    let slot = p.slots(&agent).acquire_owned().await.ok();
    let admitted = admit(&p.fleet, &agent, &repo, service).await;
    let token = match admitted {
        Ok(token) => token,
        Err((status, body)) => {
            journal.write(status, 0, "");
            return text(status, body);
        }
    };
    if declared(&parts.headers).is_some_and(|len| len > UPLOAD) {
        return too_large(&journal);
    }
    let (refs, prefix, body) = match pushed(method, service, body, COMMANDS_DEADLINE).await {
        Ok(read) => read,
        Err((status, why)) => {
            journal.write(status, 0, &format!(" error: {}", why.trim_end()));
            return text(status, why);
        }
    };
    let push = refs.map(|refs| Push::new(&p.fleet, &name, &repo, refs));
    let moved = relay::Progress::default();
    let upload = Upload::new(prefix, body, journal.up(), UPLOAD, moved.clone());
    let url = format!("{}{path}{}", git_url(&p.fleet), query(&parts));
    let sent = outbound(&p.http, &parts, url, &token).body(reqwest::Body::wrap(upload)).send();
    match relay::silent(sent, &moved, IDLE).await {
        Ok(Ok(resp)) => answer(resp, journal, push, slot),
        Ok(Err(_)) if journal.sent() > UPLOAD => {
            if let Some(push) = push {
                push.record(StatusCode::PAYLOAD_TOO_LARGE);
            }
            too_large(&journal)
        }
        Ok(Err(e)) => unreachable(&journal, push, &source_chain(&e)),
        Err(why) => unreachable(&journal, push, &why),
    }
}

/// A push's ref updates, the bytes read for them and the rest of the
/// body; any other request's body as it is.
async fn pushed(
    method: &str,
    service: Service,
    body: Body,
    deadline: Duration,
) -> Result<(Option<Vec<RefUpdate>>, Bytes, Body), Refusal> {
    if method != "POST" || service != Service::ReceivePack {
        return Ok((None, Bytes::new(), body));
    }
    let (refs, prefix, body) = commands(body, deadline).await?;
    Ok((Some(refs), prefix, body))
}

/// The request's path below `/v1/git`: axum's `nest` strips `/v1`.
fn upstream_path(path: &str) -> &str {
    let path = path.strip_prefix("/v1").unwrap_or(path);
    path.strip_prefix("/git").unwrap_or(path)
}

fn query(parts: &Parts) -> String {
    parts.uri.query().map_or_else(String::new, |q| format!("?{q}"))
}

fn git_url(fleet: &Fleet) -> String {
    fleet.settings().github.as_ref().map_or_else(String::new, |c| c.git_url.clone())
}

/// The gateway's kill and hold gate ([`gateway::gate`]: `kill_switch`,
/// `agent_stopped`), then the caller's `git_grants` row of `repo`. A
/// refusal is `403` with the gate's message; a DB failure `503`.
async fn grants(fleet: &Fleet, agent: &str, repo: &str) -> Result<Vec<GrantRow>, Refusal> {
    let (f, a, r) = (fleet.clone(), agent.to_owned(), repo.to_owned());
    let found = blocking(move || {
        let db = f.reader().map_err(|e| error_body(&e))?;
        if let Err(stop) = gateway::gate(db.db(), &a) {
            return Ok(Err(stop));
        }
        git::row(db.db(), &a, &r).map(Ok).map_err(|e| error_body(&e))
    })
    .await;
    let unavailable = |why: &str| {
        let body = format!("daffy: fleetd cannot read git_grants: {why}\n");
        (StatusCode::SERVICE_UNAVAILABLE, body)
    };
    match found {
        Ok(Ok(row)) => Ok(row.into_iter().collect()),
        Ok(Err(Stop::Refused(r))) => {
            Err((StatusCode::FORBIDDEN, format!("daffy: {}\n", r.message)))
        }
        Ok(Err(Stop::Failed(why) | Stop::Pending(why))) => Err(unavailable(&why)),
        Err(e) => Err(unavailable(&e.error)),
    }
}

/// The gate and the grant check (invariant 4), then a token with at
/// least `refresh_before` left (invariant 3): `read` for upload-pack,
/// `write` for receive-pack. Else the status and body of the refusal.
/// The caller holds its slot throughout, so a grant revoked while it
/// waited for one is refused here (daffy-48110e).
async fn admit(fleet: &Fleet, agent: &str, repo: &str, service: Service) -> Result<Token, Refusal> {
    let rows = grants(fleet, agent, repo).await?;
    let access = match git::git_access(&rows, agent, repo, service) {
        GitAccess::Allowed(access) => access,
        refused => {
            let body = refused.refusal(agent, repo).unwrap_or_default();
            return Err((StatusCode::FORBIDDEN, body));
        }
    };
    let unavailable = |body: String| (StatusCode::SERVICE_UNAVAILABLE, body);
    let app = github::app(fleet).ok_or_else(|| unavailable(NO_KEY.to_owned()))?;
    let scope = Scope::git(&repo.to_ascii_lowercase(), access == Access::Write)
        .ok_or_else(|| (StatusCode::FORBIDDEN, REFUSED.to_owned()))?;
    app.mint(Use::Git, &scope).await.map_err(|e| {
        unavailable(format!(
            "daffy: fleetd cannot get a GitHub token for {repo}: {e}. Alert github_app_down \
             has the details.\n"
        ))
    })
}

/// How long a push's body may take to reach the flush that ends its ref
/// updates. git sends them before its pack, so a stalled read is refused
/// with `408` rather than holding one of the agent's [`CONNECTIONS`]
/// slots uncounted (daffy-0ca177).
const COMMANDS_DEADLINE: Duration = Duration::from_secs(30);

/// A push's body: its ref updates, the bytes read for them, and the rest
/// of the body. Else `400` (not ref updates, or the body ended first),
/// `408` (no ref updates within `deadline`) or `413` (no flush within
/// 64 KB). `pub(super)` for the tests' short deadline.
pub(super) async fn commands(
    body: Body,
    deadline: Duration,
) -> Result<(Vec<RefUpdate>, Bytes, Body), Refusal> {
    if let Ok(read) = timeout(deadline, prefix(body)).await {
        return read;
    }
    let why = format!("daffy: a push's ref updates did not arrive within {deadline:?}\n");
    Err((StatusCode::REQUEST_TIMEOUT, why))
}

/// The prefix read itself, until the flush that ends the ref updates.
async fn prefix(mut body: Body) -> Result<(Vec<RefUpdate>, Bytes, Body), Refusal> {
    let mut read: Vec<u8> = Vec::new();
    let mut at = 0;
    loop {
        match pktlines(&read, &mut at) {
            Progress::Cut if read.len() >= git::COMMANDS_MAX => {
                return Err(refused(&git::PackError::TooLong));
            }
            Progress::Cut => {}
            Progress::End => {
                if let Some(refs) = parsed(&read)? {
                    return Ok((refs, Bytes::from(read), body));
                }
            }
        }
        let frame = next(&mut body).await?;
        read.extend_from_slice(&frame);
    }
}

/// How far the pkt-lines of a push's prefix got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Progress {
    /// The pkt-line at `at` is not all there yet: read more.
    Cut,
    /// A flush ends the ref updates, or a header that is not a pkt-line's
    /// is there: let the parser judge it.
    End,
}

/// Moves `at` past every complete pkt-line of `read`, and says whether the
/// one there now ends the list. Each frame resumes at `at`, so a pkt-line
/// that is still cut is looked at again by its header, never parsed again
/// from byte 0 (daffy-0ca177). `pack.rs` owns the framing and the ref
/// updates themselves; its parser takes the whole prefix, so this scan
/// only decides when to call it.
fn pktlines(read: &[u8], at: &mut usize) -> Progress {
    while let Some(head) = read.get(*at..*at + 4) {
        let Some(len) = length(head) else { return Progress::End };
        if len < 4 {
            return Progress::End;
        }
        let Some(end) = (*at).checked_add(len) else { return Progress::End };
        if end > read.len() {
            return Progress::Cut;
        }
        *at = end;
    }
    Progress::Cut
}

/// A pkt-line's length header: four hex digits.
fn length(head: &[u8]) -> Option<usize> {
    let text = std::str::from_utf8(head).ok()?;
    if !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    usize::from_str_radix(text, 16).ok()
}

/// The ref updates once `read` holds their flush, or the parser's error.
fn parsed(read: &[u8]) -> Result<Option<Vec<RefUpdate>>, Refusal> {
    match receive_pack_commands(read) {
        Ok(refs) => Ok(refs),
        Err(e) => Err(refused(&e)),
    }
}

/// The refusal for a prefix that is not git's ref updates: `413` for one
/// over [`git::COMMANDS_MAX`] bytes, `400` otherwise.
fn refused(e: &git::PackError) -> Refusal {
    let status = match e {
        git::PackError::TooLong => StatusCode::PAYLOAD_TOO_LARGE,
        git::PackError::Invalid(_) => StatusCode::BAD_REQUEST,
    };
    (status, format!("daffy: {e}\n"))
}

/// The next frame of a push's body: `400` when it breaks, or ends before
/// the ref updates do.
async fn next(body: &mut Body) -> Result<Bytes, Refusal> {
    match std::future::poll_fn(|cx| std::pin::Pin::new(&mut *body).poll_frame(cx)).await {
        Some(Ok(frame)) => Ok(frame.into_data().unwrap_or_default()),
        Some(Err(e)) => {
            let why = format!("daffy: the push body broke: {}\n", source_chain(&e));
            Err((StatusCode::BAD_REQUEST, why))
        }
        None => {
            let why = "daffy: the push body ended before its ref updates did\n".to_owned();
            Err((StatusCode::BAD_REQUEST, why))
        }
    }
}

/// GitHub's request for git's: its method, path and query on `url`, the
/// token, and the allowed headers only. `Host` comes from `url`.
fn outbound(
    http: &reqwest::Client,
    parts: &Parts,
    url: String,
    token: &Token,
) -> reqwest::RequestBuilder {
    let mut req =
        http.request(parts.method.clone(), url).basic_auth("x-access-token", Some(token.secret()));
    for name in REQUEST_HEADERS {
        for value in parts.headers.get_all(name) {
            req = req.header(name, value);
        }
    }
    req
}

/// GitHub's answer, streamed back with the allowed headers only.
fn answer(
    resp: reqwest::Response,
    journal: Journal,
    push: Option<Push>,
    slot: Option<tokio::sync::OwnedSemaphorePermit>,
) -> Response {
    let status = resp.status();
    let mut back = HeaderMap::new();
    for name in RESPONSE_HEADERS {
        for value in resp.headers().get_all(name) {
            back.append(name, value.clone());
        }
    }
    let tail = if matches!(status.as_u16(), 401 | 403 | 404) {
        " hint: GitHub refused the App's token: is the App installed on the repo?".to_owned()
    } else {
        String::new()
    };
    let download =
        Download::new(reqwest::Body::from(resp), journal, status, tail, push, slot, IDLE);
    (status, back, Body::new(download)).into_response()
}

/// The `502` when GitHub gave no answer. A push still gets its row.
fn unreachable(journal: &Journal, push: Option<Push>, e: &str) -> Response {
    journal.write(StatusCode::BAD_GATEWAY, 0, &format!(" error: {e}"));
    if let Some(push) = push {
        push.record(StatusCode::BAD_GATEWAY);
    }
    text(StatusCode::BAD_GATEWAY, format!("daffy: GitHub unreachable: {e}\n"))
}

/// The request body's `Content-Length`, if it has one.
fn declared(headers: &HeaderMap) -> Option<u64> {
    headers.get(header::CONTENT_LENGTH)?.to_str().ok()?.parse().ok()
}

/// The `413` for a request body over [`UPLOAD`], declared or sent.
fn too_large(journal: &Journal) -> Response {
    journal.write(StatusCode::PAYLOAD_TOO_LARGE, 0, &format!(" error: body over {UPLOAD} bytes"));
    let body = format!("daffy: a git request body is at most {UPLOAD} bytes\n");
    text(StatusCode::PAYLOAD_TOO_LARGE, body)
}

/// A `text/plain` answer: git prints its lines as `remote: ...`.
fn text(status: StatusCode, body: String) -> Response {
    (status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
}
