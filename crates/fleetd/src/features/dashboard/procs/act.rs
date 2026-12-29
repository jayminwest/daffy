//! A run's actions (`fleetd/dashboard.md`, "Actions"), each by the
//! operator's actor (`dashboard:<email>`) through `proc_runner`, as
//! `daffy proc`'s:
//!
//! - `POST /runs/<id>/cancel {reason}`: while queued, starting or running;
//!   303 to the run.
//! - `POST /runs/<id>/resume`: a failed or cancelled run whose code is in
//!   `RESUMABLE` is queued again; 303 to the run.
//! - `POST /runs/<id>/fork {at, version?}`: a new run of an ended one,
//!   calls `1..at-1` copied; 303 to the new run.
//!
//! A refusal is 409 with the run's page under the error box; an unknown
//! run the 404 page.

use axum::Router;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::post;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::procedures::runner::ENDED;
use daffy_core::fleet::procedures::{RESUMABLE, RunRow};

use super::{is_live, run};
use crate::features::dashboard::post::{Post, conflict, see_other};
use crate::features::dashboard::ui;
use crate::features::dashboard::ui::Html;
use crate::features::dashboard::ui::control::{Button, Input, labelled};
use crate::features::dashboard::ui::fields::{self, Form};
use crate::features::dashboard::ui::notice::{Line, Look, phrase};
use crate::features::dashboard::{Dash, error_box, not_found};
use crate::features::proc_runner::{cancel_run, fork_run, resume_run};
use crate::fleet::error_body;

pub(super) fn routes() -> Router<Dash> {
    Router::new()
        .route("/runs/{run}/cancel", post(cancel))
        .route("/runs/{run}/resume", post(resume))
        .route("/runs/{run}/fork", post(fork))
}

fn resumable(r: &RunRow) -> bool {
    ["failed", "cancelled"].contains(&r.status.as_str())
        && r.error_code.as_deref().is_some_and(|c| RESUMABLE.contains(&c))
}

/// The run page's actions: Cancel while it runs; Resume when it may be
/// queued again; Fork after its last call (`calls`: its journal's length)
/// once it has ended. A read-only operator has none (`fleetd/auth.md`,
/// "Writes").
pub(super) fn actions(r: &RunRow, calls: usize) -> Html {
    if !ui::limits::writes() {
        return Html::default();
    }
    let id = r.run;
    let mut out = Html::default();
    let sp = Html::text(" ");
    if is_live(&r.status) {
        let body = labelled("Reason", Input::text("reason").size(30))
            .then(&sp)
            .then(&Button::new("Cancel run").submit().html());
        out.push(&fields::post(None, Form::Action, &format!("/runs/{id}/cancel"), &body));
    }
    if resumable(r) {
        let body = Button::new("Resume").submit().title("Queue it again in the same epoch").html();
        out.push(&fields::post(None, Form::Action, &format!("/runs/{id}/resume"), &body));
    }
    if ENDED.contains(&r.status.as_str()) {
        let version = Input::text("version").size(4).placeholder(&format!("v{}", r.version));
        let body = Input::hidden("at", calls + 1)
            .html()
            .then(&labelled("Version", version))
            .then(&sp)
            .then(&Button::new("Fork").submit().title("A new run with every call copied").html());
        out.push(&fields::post(None, Form::Action, &format!("/runs/{id}/fork"), &body));
        let hint =
            Line::new().text("Fork on a journal row runs that call and the ones after it again.");
        out.push(&phrase(None, Look::Hint, &hint));
    }
    fields::bar(Some("run-actions"), &out).then(&Html::text("\n"))
}

/// A journal row's "fork" button: a new run from call `n` on; nothing
/// while the run is live.
pub(super) fn fork_here(r: &RunRow, n: u32) -> Html {
    if !ENDED.contains(&r.status.as_str()) {
        return Html::default();
    }
    let body = Input::hidden("at", n)
        .html()
        .then(&Button::new("fork").submit().title(&format!("Fork at call {n}")).html());
    fields::post(None, Form::Action, &format!("/runs/{}/fork", r.run), &body)
}

async fn answer<T>(
    d: &Dash,
    p: &Post,
    id: u64,
    done: Result<T, ErrorBody>,
    to: impl FnOnce(T) -> String,
) -> Response {
    let e = match done {
        Ok(v) => return see_other(&to(v)),
        Err(e) if e.code == "not_found" => {
            return not_found(&d.fleet, &p.user, &p.headers, &p.uri).await;
        }
        Err(e) => e,
    };
    let fleet = d.fleet.clone();
    let main = crate::features::dashboard::blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        run::main(&fleet, &db, id).map(Option::unwrap_or_default)
    })
    .await;
    let boxes = error_box(&e);
    let main = main.map(|m| format!("{boxes}{m}"));
    let page = format!("/runs/{id}");
    conflict(d, (&p.user, &p.headers), &page, &format!("run {id}"), &boxes, main).await
}

async fn cancel(State(d): State<Dash>, Path(run): Path<String>, p: Post) -> Response {
    let Ok(id) = run.parse::<u64>() else {
        return not_found(&d.fleet, &p.user, &p.headers, &p.uri).await;
    };
    let done = cancel_run(&d.fleet, id, p.user.actor(), p.field("reason")).await;
    answer(&d, &p, id, done, |()| format!("/runs/{id}")).await
}

async fn resume(State(d): State<Dash>, Path(run): Path<String>, p: Post) -> Response {
    let Ok(id) = run.parse::<u64>() else {
        return not_found(&d.fleet, &p.user, &p.headers, &p.uri).await;
    };
    let done = resume_run(&d.fleet, id, p.user.actor()).await;
    answer(&d, &p, id, done, |r| format!("/runs/{r}")).await
}

async fn fork(State(d): State<Dash>, Path(run): Path<String>, p: Post) -> Response {
    let Ok(id) = run.parse::<u64>() else {
        return not_found(&d.fleet, &p.user, &p.headers, &p.uri).await;
    };
    let at = u32::try_from(p.number("at")).unwrap_or(0);
    let version = p.field("version");
    let version = version.trim_start_matches('v').parse().ok();
    let done = fork_run(&d.fleet, id, at, version, p.user.actor()).await;
    answer(&d, &p, id, done, |r| format!("/runs/{r}")).await
}
