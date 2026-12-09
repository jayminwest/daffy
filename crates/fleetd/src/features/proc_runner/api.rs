//! The runner API (`fleetd/procedures.md`, "Runner API"): what `agentd
//! proc` on a run's VM asks, as `Run(run, pass)`. Each answer is one
//! transaction of `daffy_core::fleet::procedures::runner`; a pass that is
//! not its run's current one gets 409 `stale_pass`, an ended run's 409
//! `run_ended`, and the runner stops.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::procedures::logs;
use daffy_core::fleet::procedures::runner::{self, Reported};
use daffy_core::procedure::wire::{CallDone, Heartbeat, Logs, Report, RunEnd};
use serde::Serialize;
use serde_json::json;

use super::Runs;
use crate::http::{self, Run};

pub(super) fn routes(runs: Runs) -> Router {
    Router::new()
        .route("/proc/run", get(run))
        .route("/proc/heartbeat", post(heartbeat))
        .route("/proc/calls/{n}", post(report))
        .route("/proc/calls/{n}/done", post(done))
        .route("/proc/logs", post(logs))
        .route("/proc/end", post(end))
        .with_state(runs)
}

/// The status of a refusal: 409 for the ones that stop or fail a run.
fn status(code: &str) -> StatusCode {
    match code {
        "not_found" => StatusCode::NOT_FOUND,
        "invalid" => StatusCode::BAD_REQUEST,
        "conflict" | "stale_pass" | "run_ended" | "diverged" | "too_many" => StatusCode::CONFLICT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn answer<T: Serialize>(out: Result<T, ErrorBody>) -> Response {
    match out {
        Ok(v) => Json(v).into_response(),
        Err(e) => http::error(status(&e.code), &e),
    }
}

async fn run(State(runs): State<Runs>, c: Run) -> Response {
    let every = runs.fleet.settings().proc.heartbeat;
    let ms = u64::try_from(every.as_millis()).unwrap_or(u64::MAX);
    answer(runs.write(move |db| runner::take(db, c.run, c.pass, ms)).await)
}

async fn heartbeat(State(runs): State<Runs>, c: Run, Json(h): Json<Heartbeat>) -> Response {
    let out = runs.write(move |db| runner::beat(db, c.run, c.pass, &h.runtime)).await;
    answer(out.map(|()| json!({})))
}

async fn report(
    State(runs): State<Runs>,
    c: Run,
    Path(n): Path<u32>,
    Json(r): Json<Report>,
) -> Response {
    match runs.write(move |db| runner::report(db, c.run, c.pass, n, &r)).await {
        Ok(Reported::Decided(d)) => Json(d).into_response(),
        Ok(Reported::Failed { code, message, freed }) => {
            runs.free(freed).await;
            let hint = Some(format!("'daffy proc status {}' shows the run", c.run.0));
            http::error(StatusCode::CONFLICT, &ErrorBody::new(code, message, hint))
        }
        Err(e) => answer::<()>(Err(e)),
    }
}

async fn done(
    State(runs): State<Runs>,
    c: Run,
    Path(n): Path<u32>,
    Json(d): Json<CallDone>,
) -> Response {
    let max = runs.fleet.settings().proc.max_result;
    answer(runs.write(move |db| runner::call_done(db, c.run, c.pass, n, &d, max)).await)
}

/// The run's console lines: checked as any runner request, then stored.
async fn logs(State(runs): State<Runs>, c: Run, Json(l): Json<Logs>) -> Response {
    let out = runs.write(move |db| logs::append(db, c.run, c.pass, &l.lines)).await;
    answer(out.map(|()| json!({})))
}

async fn end(State(runs): State<Runs>, c: Run, Json(e): Json<RunEnd>) -> Response {
    let max = runs.fleet.settings().proc.max_result;
    match runs.write(move |db| runner::end(db, c.run, c.pass, &e, max)).await {
        Ok(freed) => {
            runs.free(freed).await;
            runs.wake();
            Json(json!({})).into_response()
        }
        Err(e) => answer::<()>(Err(e)),
    }
}
