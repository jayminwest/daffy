//! Old URLs (`fleetd/dashboard.md`, "Old URLs"; M9): the `GET` paths of
//! the M4 tabs answer `301 Moved Permanently` to their page, with the
//! query kept, and their streams `204 No Content`, so an `EventSource`
//! stops and a reload follows the redirect. Posts keep their paths. An
//! unknown agent is a 404 on the new path. `/changelog` is an alias of the
//! Releases page (`releases`): the same redirect, and no stream.

use axum::Router;
use axum::http::header::LOCATION;
use axum::http::{HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use super::Dash;
use super::heads::Tab;
use crate::features::auth::Operator;

/// The moved pages this module answers, and their streams. The editor's
/// old path is the definition module's, whose save posts to it
/// ([`to_harness`]).
pub(super) fn routes() -> Router<Dash> {
    Router::new()
        .route(
            "/agents/{agent}/inbox",
            get(|_: Operator, uri: Uri| async move { to(&uri, "/inbox", Tab::Trigger) }),
        )
        .route(
            "/agents/{agent}/files",
            get(|_: Operator, uri: Uri| async move { to(&uri, "/files", Tab::Files) }),
        )
        .route("/agents/{agent}/inbox/stream", get(gone))
        .route("/agents/{agent}/definition/stream", get(gone))
        .route("/agents/{agent}/files/stream", get(gone))
        .route("/changelog", get(to_releases))
        .route("/changelog/stream", get(gone))
}

/// `GET /changelog`: the Releases page's alias, with the query kept.
async fn to_releases(_: Operator, uri: Uri) -> Response {
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    let new = format!("/releases{query}");
    let to = HeaderValue::from_str(&new).unwrap_or_else(|_| HeaderValue::from_static("/releases"));
    (StatusCode::MOVED_PERMANENTLY, [(LOCATION, to)]).into_response()
}

/// `GET /agents/<a>/definition`: the Harness page.
pub(super) async fn to_harness(_: Operator, uri: Uri) -> Response {
    to(&uri, "/definition", Tab::Harness)
}

/// The Overview's query is the log's: `/agents/<a>?<q>` with `kind`, `q`
/// or `before` was the log page's.
pub(super) fn is_log_query(q: &[(String, String)]) -> bool {
    q.iter().any(|(k, _)| matches!(k.as_str(), "kind" | "q" | "before"))
}

/// 301 from `uri` (`/agents/<a>` then `old`) to `tab`'s page of the same
/// agent, with `uri`'s query. The agent stays as the request wrote it.
pub(super) fn to(uri: &Uri, old: &str, tab: Tab) -> Response {
    let agent = uri.path().strip_suffix(old).unwrap_or(uri.path());
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    let new = format!("{agent}{}{query}", tab.path());
    let to = HeaderValue::from_str(&new).unwrap_or_else(|_| HeaderValue::from_static("/"));
    (StatusCode::MOVED_PERMANENTLY, [(LOCATION, to)]).into_response()
}

/// An old stream: no content, so the browser's `EventSource` stops.
async fn gone(_: Operator) -> StatusCode {
    StatusCode::NO_CONTENT
}
