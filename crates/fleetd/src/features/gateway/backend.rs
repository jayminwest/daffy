//! The seam between the gateway and its backends: [`Backend`] is what the
//! gateway asks of an MCP server (`tools/list`, `tools/call`), and
//! [`use_backend`] picks the one this fleetd uses. The MCP Streamable HTTP
//! client ([`super::mcp::Client`]) implements it; tests plug in a fake.
//! Each request goes to an [`Endpoint`]: a URL, and for a `github-app`
//! backend the [`Bearer`] fleetd sends on every POST of it.

use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use daffy_core::fleet::gateway::Reply;
use daffy_core::fleet::gateway::catalog::Tool;
use serde_json::Value;

use crate::Fleet;
use crate::feature::BoxFuture;

/// A credential fleetd sends as `Authorization: Bearer <it>`: the GitHub
/// App's gateway token. `Debug` shows no byte of it, so no log line,
/// event or error text that prints an [`Endpoint`] holds it.
#[derive(Clone, PartialEq, Eq)]
pub struct Bearer(String);

impl Bearer {
    #[must_use]
    pub fn new(secret: String) -> Self {
        Self(secret)
    }

    /// The credential itself: for the `Authorization` header only.
    #[must_use]
    pub fn secret(&self) -> &str {
        &self.0
    }

    /// `text` with the credential replaced by `<redacted>`: for any text
    /// that may echo a request.
    #[must_use]
    pub fn redact(&self, text: &str) -> String {
        crate::github_app::redact(text, &[&self.0])
    }

    /// `value` with the credential replaced by `<redacted>` in every
    /// string it holds, at any depth: for a result that may echo a
    /// request. Its shape and its keys stay as they are.
    #[must_use]
    pub fn redact_value(&self, value: Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.redact(&text)),
            Value::Array(items) => {
                let items = items.into_iter().map(|v| self.redact_value(v)).collect();
                Value::Array(items)
            }
            Value::Object(fields) => {
                let fields = fields.into_iter().map(|(k, v)| (k, self.redact_value(v))).collect();
                Value::Object(fields)
            }
            other => other,
        }
    }
}

impl fmt::Debug for Bearer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Bearer(<redacted>)")
    }
}

/// Where one request goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// The backend's URL.
    pub url: String,
    /// `Some` for a `github-app` backend: sent on `initialize`,
    /// `tools/list` and `tools/call`.
    pub bearer: Option<Bearer>,
}

impl Endpoint {
    /// `text` with the bearer, if any, replaced by `<redacted>`.
    #[must_use]
    pub fn redact(&self, text: String) -> String {
        match &self.bearer {
            Some(b) => b.redact(&text),
            None => text,
        }
    }

    /// `value` with the bearer, if any, replaced by `<redacted>` in every
    /// string it holds; see [`Bearer::redact_value`].
    #[must_use]
    pub fn redact_value(&self, value: Value) -> Value {
        match &self.bearer {
            Some(b) => b.redact_value(value),
            None => value,
        }
    }

    /// `reply` with the bearer, if any, replaced by `<redacted>` in its
    /// result: a backend may echo a request in what it returns.
    #[must_use]
    pub fn redact_reply(&self, reply: Reply) -> Reply {
        match reply {
            Reply::Ok(value) => Reply::Ok(self.redact_value(value)),
            Reply::ToolError(text) => Reply::ToolError(self.redact(text)),
            Reply::NotSent(text) => Reply::NotSent(self.redact(text)),
            Reply::Unknown => Reply::Unknown,
        }
    }
}

impl From<String> for Endpoint {
    /// An endpoint with no bearer: an `integration` backend.
    fn from(url: String) -> Self {
        Self { url, bearer: None }
    }
}

impl From<&str> for Endpoint {
    fn from(url: &str) -> Self {
        url.to_owned().into()
    }
}

/// An MCP server as the gateway sees it. Each method takes owned values,
/// so its future can outlive the request that asked.
pub trait Backend: Send + Sync {
    /// `tools/list` of the backend at `to`, every page; the error text
    /// goes in `tool_backends.error`.
    fn list(&self, to: Endpoint) -> BoxFuture<Result<Vec<Tool>, String>>;

    /// `tools/call` of tool `name` with `args` at `to` for `origin`, its
    /// result mapped as `fleetd/gateway.md`, "Call" says. The gateway
    /// bounds it with `gateway.call_timeout`.
    fn call(&self, to: Endpoint, name: String, args: Value, origin: Origin) -> BoxFuture<Reply>;
}

/// Who makes a call, as the backend sees it (`fleetd/gateway.md`, "Call"):
/// sent on the `tools/call` POST as [`AGENT`] and [`IDEMPOTENCY_KEY`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    /// The caller's verified path: an agent, or a child such as
    /// `researcher/verifier`.
    pub agent: String,
    /// The call's key, `<agent>/<epoch>/<step_id>/<n>`: the same for every
    /// send of one logged call, so a backend can drop a repeat.
    pub key: String,
}

/// The header that names [`Origin::agent`].
pub const AGENT: &str = daffy_core::proxy::AGENT;
/// The header that holds [`Origin::key`].
pub const IDEMPOTENCY_KEY: &str = "idempotency-key";

/// The backend of a fleetd with no MCP client: every list fails and every
/// call is `backend_failed` (nothing is sent).
pub(super) struct NoClient;

const NO_CLIENT: &str = "this fleetd has no MCP client";

impl Backend for NoClient {
    fn list(&self, _: Endpoint) -> BoxFuture<Result<Vec<Tool>, String>> {
        Box::pin(async { Err(NO_CLIENT.to_owned()) })
    }

    fn call(&self, _: Endpoint, _: String, _: Value, _: Origin) -> BoxFuture<Reply> {
        Box::pin(async { Reply::NotSent(NO_CLIENT.to_owned()) })
    }
}

/// The fleet's one backend slot ([`Fleet::shared`]).
struct Slot(RwLock<Arc<dyn Backend>>);

fn slot(fleet: &Fleet) -> Arc<Slot> {
    fleet.shared(|| Slot(RwLock::new(Arc::new(NoClient))))
}

/// The backend the gateway sends to now.
#[must_use]
pub fn backend(fleet: &Fleet) -> Arc<dyn Backend> {
    slot(fleet).0.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Makes `backend` the one this fleetd sends every later call and list to.
pub fn use_backend(fleet: &Fleet, backend: Arc<dyn Backend>) {
    *slot(fleet).0.write().unwrap_or_else(PoisonError::into_inner) = backend;
}
