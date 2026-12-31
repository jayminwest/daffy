//! fleetd's two HTTP ports (`fleetd/supervision.md`, "Process and files").
//!
//! - 8000, private: the agent API under `/v1/` and the dashboard at every
//!   other path. Every request passes auth first ([`crate::features::auth`],
//!   `fleetd/auth.md`), before routing: a request with `X-Exedev-Source-Vm`
//!   and no right edge secret is 401 under enforce ([`crate::edge`]), no
//!   `X-Exedev-Source-Vm` on `/v1/` is
//!   401, an agent on a dashboard path is 403, and a person needs a login
//!   among the operators. So no path, known or not, answers the wrong
//!   caller with data.
//! - 8001, public: only the routes features mount as public (`POST /proc/<name>`). Every
//!   other path is 404; `/v1/` is not there at all.

use axum::Json;
use axum::Router;
use axum::extract::{FromRequestParts, Request};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::auth::proxy::OperatorAuth;
use daffy_core::fleet::auth::{Refusal, User, is_agent_path};
use daffy_core::fleet::{AgentName, CallerError};
use daffy_core::procedure::journal::RunId;

use crate::features::{auth, dashboard};
use crate::{Fleet, machines};

/// The agent that sent a `/v1/` request. Take it as a handler argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller(pub AgentName);

/// The pass of a procedure run whose VM sent a `/v1/` request (caller
/// `Run`, `fleetd/procedures.md`, "Runner API"); the auth layer let it
/// through only on a path a run may use. Take it as a handler argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub run: RunId,
    pub pass: u32,
}

/// The VM that sent a `/v1/` request: an agent's or a run's. The model
/// proxy and the gateway take it: both serve either.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vm {
    Agent(AgentName),
    Run(Run),
}

/// The TCP peer of a request's connection, a request extension that
/// `serve` sets: for the edge check's journal line (`fleetd/auth.md`,
/// "Edge secret"). It is no identity: the edge comes over loopback, as
/// any local process does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer(pub std::net::SocketAddr);

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = Response;

    fn from_request_parts(
        parts: &mut Parts,
        _: &S,
    ) -> impl Future<Output = Result<Self, Response>> + Send {
        // Set by the auth layer on `/v1`; a route mounted elsewhere has no caller.
        let caller = parts.extensions.get::<AgentName>().cloned().map(Caller);
        std::future::ready(
            caller.ok_or_else(|| auth::json(&Refusal::NotAgent(CallerError::NoCaller))),
        )
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Run {
    type Rejection = Response;

    fn from_request_parts(
        parts: &mut Parts,
        _: &S,
    ) -> impl Future<Output = Result<Self, Response>> + Send {
        // Set by the auth layer for a run's VM.
        let run = parts.extensions.get::<Run>().copied();
        std::future::ready(run.ok_or_else(|| auth::json(&Refusal::NotAgent(CallerError::NoCaller))))
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Vm {
    type Rejection = Response;

    fn from_request_parts(
        parts: &mut Parts,
        _: &S,
    ) -> impl Future<Output = Result<Self, Response>> + Send {
        let run = parts.extensions.get::<Run>().copied().map(Vm::Run);
        let vm = run.or_else(|| parts.extensions.get::<AgentName>().cloned().map(Vm::Agent));
        std::future::ready(vm.ok_or_else(|| auth::json(&Refusal::NotAgent(CallerError::NoCaller))))
    }
}

/// `status` with an `{error, code, hint}` body.
#[must_use]
pub fn error(status: StatusCode, body: &ErrorBody) -> Response {
    (status, Json(body)).into_response()
}

async fn no_route() -> Response {
    error(StatusCode::NOT_FOUND, &ErrorBody::new("not_found", "no such path", None))
}

/// Port 8000's 404: the dashboard's page for an operator on a dashboard
/// path (it lists the agents), else `{error, code, hint}`: an agent on
/// `/v1/…`, or a person with no login on a [`auth::STATIC`] path.
///
/// [`auth::STATIC`]: daffy_core::fleet::auth::STATIC
async fn private_404(fleet: Fleet, req: Request) -> Response {
    match req.extensions().get::<User>() {
        Some(user) if !is_agent_path(req.uri().path()) => {
            dashboard::not_found(&fleet, user, req.headers(), req.uri()).await
        }
        _ => no_route().await,
    }
}

/// Port 8000: `agent` (every feature's agent routes) under `/v1` (omitted in
/// `proxy` mode, where `/v1/*` lives on `--agent-listen`) and `dashboard`
/// (every feature's dashboard routes, with the fleet's dashboard limits:
/// [`dashboard::limits`]) at the root, all behind the auth layer, with
/// [`private_404`] for the rest.
pub(crate) fn private(agent: Router, dashboard: Router, fleet: &Fleet) -> Router {
    let f = fleet.clone();
    let mut router = Router::new();
    if fleet.settings().proxy.operator_auth == OperatorAuth::ExeDev {
        router = router.nest("/v1", agent);
    }
    router
        .merge(dashboard.layer(middleware::from_fn_with_state(fleet.clone(), dashboard::limits)))
        .fallback(move |req: Request| private_404(f.clone(), req))
        .layer(middleware::from_fn_with_state(fleet.clone(), auth::check))
}

/// Port 8081 (`--agent-listen`): `POST /v1/enroll` (unauthenticated) and
/// every other `/v1/*` route behind Ed25519 signature verification; 404 for
/// every non-`/v1/` path. No dashboard, no `/chat`, ignores
/// `X-Daffy-Proxy-Secret` and `X-Daffy-Operator-*`.
pub(crate) fn agent_listener(routes: Router, state: machines::MachineAuthState) -> Router {
    let authed = Router::new()
        .nest("/v1", routes)
        .layer(middleware::from_fn_with_state(state.clone(), machines::verify_middleware));
    Router::new()
        .route("/v1/enroll", post(machines::enroll_handler))
        .with_state(state)
        .merge(authed)
        .fallback(no_route)
}

/// Port 8001: `routes` (every feature's public routes) and 404 for the rest.
pub(crate) fn public(routes: Router) -> Router {
    routes.fallback(no_route)
}
