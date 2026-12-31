//! Auth on port 8000 (`fleetd/auth.md`): one layer, [`check`], in front of
//! every route and the fallback. It sorts the request into a caller and
//! asks [`daffy_core::fleet::auth::allow`] before any handler runs. A
//! handler then takes [`crate::http::Caller`] (an agent, on `/v1/…`),
//! [`crate::http::Run`] or [`crate::http::Vm`] (a run's VM, on its paths) or
//! [`Operator`] (a person, on a dashboard path), never a raw header.
//!
//! Not a [`crate::Feature`]: it has no table (`login_refused` is a
//! `fleet_events` kind) and mounts no route; `http::private` puts the layer
//! on the port.
//!
//! - A refused login gets a page with no fleet data (401: no login, 403:
//!   not an operator) and a coalesced `login_refused` row. A read-only
//!   operator's refused write gets the plain 403 `read_only` page and no
//!   row (`fleetd/auth.md`, "Writes").
//!   It is the dashboard's frame with no menu, so it has the stylesheet,
//!   which every person may read ([`auth::STATIC`]).
//! - An agent on a dashboard path, and a write from another origin, get an
//!   `{error, code, hint}` body.
//! - Every dashboard answer, refused or not, has the headers of "Response
//!   headers".

use axum::extract::{FromRequestParts, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, HeaderName, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::auth::proxy::{self, OperatorAuth};
use daffy_core::fleet::auth::{self, Caller, Headers, Refusal, User};

use crate::features::dashboard::{self, page::Head, page::Theme, page::html};
use crate::http::Peer;
use crate::{Fleet, blocking, edge, fleet::error_body, http};

/// The operator who sent a dashboard request. Take it as a handler
/// argument; its [`User::actor`] is the actor of the change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operator(pub User);

impl<S: Send + Sync> FromRequestParts<S> for Operator {
    type Rejection = Response;

    fn from_request_parts(
        parts: &mut Parts,
        _: &S,
    ) -> impl Future<Output = Result<Self, Response>> + Send {
        // Set by `check`; a route mounted elsewhere has no operator.
        let user = parts.extensions.get::<User>().cloned().map(Operator);
        std::future::ready(user.ok_or_else(|| {
            let body = ErrorBody::new("no_login", "no operator for this route", None);
            http::error(StatusCode::UNAUTHORIZED, &body)
        }))
    }
}

/// "Response headers" of `fleetd/auth.md`: on every dashboard answer.
const DASHBOARD_HEADERS: [(HeaderName, &str); 4] = [
    (CACHE_CONTROL, "no-store"),
    (CONTENT_SECURITY_POLICY, "default-src 'self'; frame-ancestors 'none'; form-action 'self'"),
    (X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (REFERRER_POLICY, "same-origin"),
];

/// The layer: in `proxy` mode, [`check_proxy`] (never reads `X-Exedev-*`);
/// otherwise the edge secret ([`edge::check`]), then the caller, then
/// [`auth::allow`], then the handler or the refusal.
pub(crate) async fn check(State(fleet): State<Fleet>, mut req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    let settings = fleet.settings();
    if settings.proxy.operator_auth == OperatorAuth::Proxy {
        return check_proxy(fleet, req, next, &path).await;
    }
    let (caller, verdict) = {
        let headers = Headers::new(req.headers().iter().map(|(n, v)| (n.as_str(), v.as_bytes())));
        let peer = req.extensions().get::<Peer>().map(|p| p.0);
        let caller = auth::caller_of(&headers, &settings.operators, &settings.proc.fleet_vm);
        let verdict = edge::check(&fleet, &headers, peer).await.and_then(|()| {
            auth::allow(&caller, &path, req.method().as_str(), &headers, &settings.dashboard_url)
        });
        (caller, verdict)
    };
    let mut res = match verdict {
        Ok(()) => {
            match caller {
                Caller::Agent(Ok(name)) => {
                    req.extensions_mut().insert(name);
                }
                Caller::Run { run, pass } => {
                    req.extensions_mut().insert(http::Run { run, pass });
                }
                Caller::Operator(user) => {
                    req.extensions_mut().insert(user);
                }
                Caller::Agent(Err(_)) | Caller::Stranger(_) | Caller::Anonymous => {}
            }
            next.run(req).await
        }
        Err(refusal) => {
            let res = answer(&fleet, &refusal, Theme::of(req.headers()));
            record(&fleet, refusal, path.clone()).await;
            res
        }
    };
    if !auth::is_agent_path(&path) {
        for (name, value) in DASHBOARD_HEADERS {
            res.headers_mut().insert(name, HeaderValue::from_static(value));
        }
    }
    res
}

/// Reverse-proxy operator auth (`fleetd/self-hosted.md`, "Operator auth on
/// `:8000`"): checks `X-Daffy-Proxy-Secret` before any route or allowlist
/// check (`401 unauthorized`), checks `X-Daffy-Operator-Id` against the
/// allowlist (`403 not_operator`), keeps `read_only` + `Origin` +
/// `Sec-Fetch-Site` checks on non-`GET`/`HEAD` dashboard requests, and never
/// reads `X-Exedev-*`.
async fn check_proxy(fleet: Fleet, mut req: Request, next: Next, path: &str) -> Response {
    let settings = fleet.settings();
    let outcome = {
        let headers = Headers::new(req.headers().iter().map(|(n, v)| (n.as_str(), v.as_bytes())));
        proxy::verify_proxy_operator(&headers, &settings.proxy.proxy_secrets, &settings.operators)
            .map(|user| {
                let verdict = if auth::is_agent_path(path) {
                    Ok(())
                } else {
                    auth::allow(
                        &Caller::Operator(user.clone()),
                        path,
                        req.method().as_str(),
                        &headers,
                        &settings.dashboard_url,
                    )
                };
                (user, verdict)
            })
    };
    let mut res = match outcome {
        Ok((user, Ok(()))) => {
            req.extensions_mut().insert(user);
            next.run(req).await
        }
        Ok((_, Err(refusal))) => {
            let res = answer(&fleet, &refusal, Theme::of(req.headers()));
            record(&fleet, refusal, path.to_owned()).await;
            res
        }
        Err(proxy::ProxyAuthError::NotOperator(user)) => {
            let refusal = Refusal::NotOperator(user);
            let res = answer(&fleet, &refusal, Theme::of(req.headers()));
            record(&fleet, refusal, path.to_owned()).await;
            res
        }
        Err(e) => {
            let status = StatusCode::from_u16(e.status_code()).unwrap_or(StatusCode::UNAUTHORIZED);
            http::error(status, &ErrorBody::new(e.code(), e.to_string(), None))
        }
    };
    if !auth::is_agent_path(path) {
        for (name, value) in DASHBOARD_HEADERS {
            res.headers_mut().insert(name, HeaderValue::from_static(value));
        }
    }
    res
}

/// Appends `login_refused` for a refused login, coalesced per user and
/// code. A failed write still refuses: the request gets no data either way.
async fn record(fleet: &Fleet, refusal: Refusal, path: String) {
    if refusal.login().is_none() {
        return;
    }
    let fleet = fleet.clone();
    let quiet = fleet.settings().alert_quiet;
    let _ = blocking(move || {
        fleet.write(|db| auth::refused(db, &refusal, &path, quiet)).map_err(|e| error_body(&e))
    })
    .await;
}

fn status(r: &Refusal) -> StatusCode {
    StatusCode::from_u16(r.status()).unwrap_or(StatusCode::FORBIDDEN)
}

/// The answer to `r`: the 401 or 403 page for a person's login, else JSON.
fn answer(fleet: &Fleet, r: &Refusal, theme: Theme) -> Response {
    if r.is_page() { page(fleet, r, theme) } else { json(r) }
}

/// `r` as `{error, code, hint}`.
pub(crate) fn json(r: &Refusal) -> Response {
    http::error(status(r), &ErrorBody::new(r.code(), r.to_string(), Some(r.hint().to_owned())))
}

/// The 401 or 403 page (artboard `Login`): the dashboard's frame with no
/// menu, then what fleetd asks for and the refusal in an alert box. It holds
/// no fleet data: no agent name, no count, no status. A refused user may
/// sign out to log in as someone else.
fn page(fleet: &Fleet, r: &Refusal, theme: Theme) -> Response {
    let (title, legend, lead) = match r {
        Refusal::NoLogin { .. } => ("401 no exe.dev login", "Sign in required", "Not signed in."),
        Refusal::ReadOnly(_) => {
            ("403 read-only operator", "Read-only operator", "Read-only operator.")
        }
        _ => ("403 not an operator", "Operator login required", "Not an operator."),
    };
    let user = match r {
        Refusal::NotOperator(user) | Refusal::ReadOnly(user) => Some(user),
        _ => None,
    };
    let head = Head { settings: fleet.settings(), now: fleet.clock().now(), theme, user };
    let main = dashboard::page::login(legend, lead, &r.to_string());
    html(status(r), dashboard::page::render(&head, None, title, main.as_str()))
}
