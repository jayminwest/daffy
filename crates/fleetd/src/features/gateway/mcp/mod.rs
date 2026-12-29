//! The MCP Streamable HTTP client (`fleetd/gateway.md`, "Call",
//! "Refresh"): the [`Backend`] of a real fleetd. The messages and the
//! result mapping are `daffy_core::fleet::gateway::mcp`; this is the HTTP
//! and the sessions.
//!
//! - One session per backend URL: `initialize`, then
//!   `notifications/initialized`, with the `Mcp-Session-Id` the server
//!   gave on every later POST. A 404 or 400 to that id (GitHub answers
//!   400) starts a new session and sends the request again, once.
//! - A session replaced while the backend still has it (a refresh) is
//!   ended with an HTTP DELETE of its id once no request uses it
//!   ([`Live`]).
//! - `list` starts a new session (a refresh is `initialize`, then
//!   `tools/list`) and reads every page.
//! - `call` carries the caller's path and the call's key as headers on
//!   its `tools/call` POST (not on `initialize`: a session is shared).
//! - `call`: nothing sent (a connect failure, or no session) is
//!   `NotSent`; an HTTP error or a broken stream is `Unknown`, since the
//!   tool may have run.
//! - A `github-app` backend's [`Endpoint`] has a bearer: it goes as
//!   `Authorization: Bearer` on every POST (`initialize`, `tools/list`,
//!   `tools/call`) and on the DELETE, and no error text or tool result
//!   ever holds it.

mod post;
mod session;
#[cfg(test)]
pub(super) mod tests;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use daffy_core::fleet::gateway::Reply;
use daffy_core::fleet::gateway::catalog::Tool;
use daffy_core::fleet::gateway::mcp;
use serde_json::Value;

use self::post::{Fail, Posted, Session, post};
use self::session::Live;
use super::Backend;
use super::backend::{AGENT, Bearer, Endpoint, IDEMPOTENCY_KEY, Origin};
use crate::feature::BoxFuture;

/// The most `tools/list` pages one refresh reads: a cursor that never ends
/// fails the refresh instead of running forever.
const MAX_PAGES: usize = 100;
/// The wait for a connection to the backend's integration.
const CONNECT: Duration = Duration::from_secs(10);

/// The client: clone it freely, the sessions are shared.
#[derive(Clone)]
pub struct Client(Arc<Inner>);

struct Inner {
    http: reqwest::Client,
    /// The last JSON-RPC request id.
    ids: AtomicU64,
    /// Each backend URL's session.
    sessions: Mutex<HashMap<String, Arc<Live>>>,
}

impl Client {
    /// A client whose every request ends within `timeout`
    /// (`gateway.call_timeout`).
    #[must_use]
    pub fn new(timeout: Duration) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT)
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self(Arc::new(Inner { http, ids: AtomicU64::new(0), sessions: Mutex::default() }))
    }
}

impl Inner {
    fn id(&self) -> u64 {
        self.ids.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Live>>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A new session with the backend at `to`, kept as its URL's session.
    /// The one it replaces ends once no request uses it.
    async fn open(&self, to: &Endpoint) -> Result<Arc<Live>, String> {
        let (url, bearer) = (to.url.as_str(), bearer(to));
        let id = self.id();
        let init = mcp::initialize(id, "fleetd", env!("CARGO_PKG_VERSION"));
        let (result, sid) = match post(&self.http, url, bearer, None, &[], &init, Some(id)).await {
            Ok(Posted::Answer(answer, sid)) => (answer?, sid),
            // A POST with no session id is never stale.
            Ok(Posted::Stale) => return Err(format!("{url}: initialize was refused")),
            Err(fail) => return Err(fail.text()),
        };
        let session = Session { id: sid, version: mcp::agreed(&result) };
        let note = mcp::initialized();
        match post(&self.http, url, bearer, Some(&session), &[], &note, None).await {
            Ok(Posted::Answer(..)) => {}
            Ok(Posted::Stale) => return Err(format!("{url}: the new session was refused")),
            Err(fail) => return Err(fail.text()),
        }
        let live = Arc::new(Live {
            session,
            url: url.to_owned(),
            bearer: to.bearer.clone(),
            http: self.http.clone(),
            ended: AtomicBool::new(false),
        });
        let replaced = self.sessions().insert(url.to_owned(), live.clone());
        if let Some(old) = replaced.and_then(Arc::into_inner) {
            old.end().await;
        }
        Ok(live)
    }

    /// The session with `to`'s URL: the kept one, else a new one.
    async fn session(&self, to: &Endpoint) -> Result<Arc<Live>, String> {
        let kept = self.sessions().get(&to.url).cloned();
        match kept {
            Some(s) => Ok(s),
            None => self.open(to).await,
        }
    }

    /// Drops `stale` as `url`'s session, unless another request already
    /// replaced it. The backend has dropped it: no DELETE.
    fn forget(&self, url: &str, stale: &Arc<Live>) {
        stale.ended.store(true, Ordering::Relaxed);
        let mut all = self.sessions();
        if all.get(url).is_some_and(|kept| Arc::ptr_eq(kept, stale)) {
            all.remove(url);
        }
    }

    /// The request `make(id)` with `headers` in `to`'s session, and its
    /// answer. A stale session is replaced and the request sent again, once.
    async fn request(
        &self,
        to: &Endpoint,
        headers: &[(&str, &str)],
        make: impl Fn(u64) -> Value,
    ) -> Result<Result<Value, String>, Fail> {
        let (url, bearer) = (to.url.as_str(), bearer(to));
        let mut session = self.session(to).await.map_err(Fail::NotSent)?;
        for _ in 0..2 {
            let id = self.id();
            let body = make(id);
            let s = Some(&session.session);
            match post(&self.http, url, bearer, s, headers, &body, Some(id)).await? {
                Posted::Answer(answer, _) => return Ok(answer),
                Posted::Stale => {
                    self.forget(url, &session);
                    session = self.open(to).await.map_err(Fail::NotSent)?;
                }
            }
        }
        Err(Fail::Unknown(format!("{url}: the backend refused a new session")))
    }

    /// `tools/list` in a new session, every page.
    async fn list(&self, to: &Endpoint) -> Result<Vec<Tool>, String> {
        self.open(to).await?;
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let result = self.request(to, &[], |id| mcp::list(id, cursor.as_deref())).await;
            let (page, next) = mcp::page(&result.map_err(Fail::text)??)?;
            tools.extend(page);
            match next {
                Some(c) => cursor = Some(c),
                None => return Ok(tools),
            }
        }
        Err(format!("tools/list: more than {MAX_PAGES} pages"))
    }

    async fn call(&self, to: &Endpoint, name: &str, args: &Value, origin: &Origin) -> Reply {
        let headers = [(AGENT, origin.agent.as_str()), (IDEMPOTENCY_KEY, origin.key.as_str())];
        match self.request(to, &headers, |id| mcp::call(id, name, args)).await {
            // A backend may echo the request in what it returns: the
            // result is redacted, its text and its JSON alike.
            Ok(Ok(result)) => to.redact_reply(mcp::reply(&result)),
            Ok(Err(error)) => Reply::ToolError(to.redact(error)),
            Err(Fail::NotSent(why)) => Reply::NotSent(to.redact(why)),
            Err(Fail::Unknown(_)) => Reply::Unknown,
        }
    }
}

/// The credential of `to`'s requests, if it has one.
fn bearer(to: &Endpoint) -> Option<&str> {
    to.bearer.as_ref().map(Bearer::secret)
}

impl Backend for Client {
    fn list(&self, to: Endpoint) -> BoxFuture<Result<Vec<Tool>, String>> {
        let inner = self.0.clone();
        Box::pin(async move { inner.list(&to).await.map_err(|why| to.redact(why)) })
    }

    fn call(&self, to: Endpoint, name: String, args: Value, origin: Origin) -> BoxFuture<Reply> {
        let inner = self.0.clone();
        Box::pin(async move { inner.call(&to, &name, &args, &origin).await })
    }
}
