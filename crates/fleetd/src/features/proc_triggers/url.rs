//! `POST /proc/<name>` on the public port (`fleetd/procedures.md`,
//! "Trigger URL"): a run whose `input.body` is the request body.
//!
//! fleetd reads no header but `Authorization` and `Content-Type`, and keeps
//! no address. Each refusal is a `proc_url_refused` row, at most one per
//! name and code per `supervision.alert_quiet` (`hook::url_refused`). The
//! rate limit counts in memory: a restart forgets it.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use daffy_core::Timestamp;
use daffy_core::fleet::Actor;
use daffy_core::fleet::procedures::hook::{self, Gate};
use daffy_core::fleet::procedures::triggers::url_input;
use serde_json::json;

use daffy_core::control::ErrorBody;

use crate::features::proc_runner::start_run_quiet;
use crate::fleet::error_body;
use crate::{Fleet, blocking};

/// The window of `daffy.fleet.proc.urlRate`.
const MINUTE: Duration = Duration::from_mins(1);

/// The trigger URL's state: the requests of the last minute, per name.
pub(super) struct Hook {
    fleet: Fleet,
    recent: Mutex<BTreeMap<String, VecDeque<Timestamp>>>,
}

impl Hook {
    pub(super) fn new(fleet: &Fleet) -> Self {
        Self { fleet: fleet.clone(), recent: Mutex::default() }
    }

    /// Counts a request for `name`; false past `urlRate` in the last
    /// minute. Names with no request in the window are forgotten.
    fn allow(&self, name: &str) -> bool {
        let now = self.fleet.clock().now();
        let rate = usize::try_from(self.fleet.settings().proc.url_rate).unwrap_or(usize::MAX);
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        recent.retain(|_, times| {
            while times.front().is_some_and(|t| now.saturating_since(*t) >= MINUTE) {
                times.pop_front();
            }
            !times.is_empty()
        });
        let times = recent.entry(name.to_owned()).or_default();
        if times.len() >= rate {
            return false;
        }
        times.push_back(now);
        true
    }

    /// Records a refusal of `name` with `code` (`proc_url_refused`), then
    /// answers `status` with `{"error": error}`.
    async fn refuse(&self, name: &str, code: &'static str, status: StatusCode) -> Response {
        let (fleet, name) = (self.fleet.clone(), name.to_owned());
        let quiet = fleet.settings().alert_quiet;
        let _ = blocking(move || {
            fleet
                .write(|db| Ok(hook::url_refused(db, &name, code, quiet)))
                .map_err(|e| error_body(&e))
        })
        .await;
        answer(status, code)
    }
}

fn answer(status: StatusCode, error: &str) -> Response {
    (status, axum::Json(json!({ "error": error }))).into_response()
}

pub(super) fn routes(hook: Arc<Hook>) -> Router {
    let max = hook.fleet.settings().proc.max_body;
    Router::new()
        .route("/proc/{name}", post(trigger))
        .layer(DefaultBodyLimit::max(max))
        .with_state(hook)
}

fn bearer(headers: &HeaderMap) -> &str {
    let auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
    auth.and_then(|a| a.strip_prefix("Bearer ")).unwrap_or_default().trim()
}

async fn trigger(
    State(h): State<Arc<Hook>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    if !h.allow(&name) {
        let mut res = h.refuse(&name, "rate_limited", StatusCode::TOO_MANY_REQUESTS).await;
        res.headers_mut().insert(header::RETRY_AFTER, header::HeaderValue::from_static("60"));
        return res;
    }
    let Ok(body) = body else {
        return h.refuse(&name, "body_too_large", StatusCode::PAYLOAD_TOO_LARGE).await;
    };
    let (fleet, n, token) = (h.fleet.clone(), name.clone(), bearer(&headers).to_owned());
    let gate = blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        hook::gate(db.db(), &n, &token).map_err(|e| ErrorBody::new(e.code(), e.to_string(), None))
    })
    .await;
    match gate {
        Ok(Gate::Open) => {}
        Ok(Gate::Unauthorized) => {
            return h.refuse(&name, "unauthorized", StatusCode::UNAUTHORIZED).await;
        }
        Ok(Gate::Off) => return h.refuse(&name, "not_found", StatusCode::NOT_FOUND).await,
        Err(_) => return answer(StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    }
    let Ok(text) = std::str::from_utf8(&body) else {
        return h.refuse(&name, "body_not_utf8", StatusCode::UNPROCESSABLE_ENTITY).await;
    };
    let content_type =
        headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let input = url_input(h.fleet.clock().now(), content_type, text);
    match start_run_quiet(&h.fleet, &name, "url", Actor::Fleetd, input).await {
        Ok(run) => (StatusCode::ACCEPTED, axum::Json(json!({ "run": run }))).into_response(),
        Err(e) => {
            let status = match e.code.as_str() {
                "kill_switch" => StatusCode::SERVICE_UNAVAILABLE,
                "queue_full" | "too_deep" => StatusCode::CONFLICT,
                "disabled" => StatusCode::NOT_FOUND,
                "not_found" => StatusCode::UNAUTHORIZED,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            let code = if status == StatusCode::NOT_FOUND { "not_found" } else { &e.code };
            answer(status, code)
        }
    }
}
