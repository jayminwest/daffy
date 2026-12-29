//! `POST /slack/events/<agent>` (`fleetd/slack.md`, "Event requests").
//! The 200 is Slack's receipt (R15): it comes after the `inbound` row
//! commits, never before.

use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use daffy_core::control::ErrorBody;
use daffy_core::slack::tables::{self, Received};
use daffy_core::slack::verify_signature;
use serde_json::{Value, json};

use super::{Slack, lock};
use crate::features::{proc_triggers, supervision};
use crate::http::error;

fn header<'a>(h: &'a HeaderMap, name: &str) -> &'a str {
    h.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default()
}

fn challenge(v: &Value) -> Response {
    Json(json!({"challenge": v["challenge"]})).into_response()
}

fn refuse(status: StatusCode, code: &str, text: &str) -> Response {
    error(status, &ErrorBody::new(code, text, None))
}

pub(super) async fn receive(
    State(s): State<Arc<Slack>>,
    Path(agent): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
    let verification = v["type"] == "url_verification";
    if verification && lock(&s.creating).contains(&agent) {
        return challenge(&v);
    }
    let a = agent.clone();
    let app = match s.read(move |db| tables::app(db.db(), &a)).await {
        Ok(Some(app)) => app,
        Ok(None) => return refuse(StatusCode::NOT_FOUND, "not_found", "no Slack app here"),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let now = s.now();
    let ts = header(&headers, "x-slack-request-timestamp");
    let sig = header(&headers, "x-slack-signature");
    if !verify_signature(&app.signing_secret, ts, &body, sig, now) {
        let n = s.bad_signature(&agent, now);
        // Once per crossing: a flood of bad requests is not a flood of rows.
        if n == super::BAD_ALERT {
            let text = format!(
                "{n} Slack requests for {agent} had a bad signature in 10 min. Someone may be calling the public endpoint. Check daffy slack status."
            );
            supervision::raise(&s.fleet, &agent, "slack_bad_signature", text).await;
        }
        return refuse(StatusCode::UNAUTHORIZED, "unauthorized", "bad signature");
    }
    if verification {
        return challenge(&v);
    }
    let (Some(event_id), Some(bot)) = (v["event_id"].as_str(), app.bot_user_id.clone()) else {
        // Not an event_callback, or an app not installed: nothing to queue.
        return StatusCode::OK.into_response();
    };
    if v["type"] != "event_callback" || !v["event"].is_object() {
        return StatusCode::OK.into_response();
    }
    let (event_id, event) = (event_id.to_owned(), v["event"].clone());
    let fleet = s.fleet.clone();
    let done = s
        .write(move |tx| {
            let got = tables::receive(tx.db(), &agent, &bot, &event_id, &event, now)?;
            // The procedures' Slack trigger, in the transaction of slack_seen:
            // a retry starts no second run.
            let runs = !matches!(got, Received::Duplicate)
                && proc_triggers::slack(&fleet, tx, (&agent, &bot), &event)?;
            Ok((got, runs))
        })
        .await;
    if matches!(done, Ok((_, true))) {
        proc_triggers::queued(&s.fleet);
    }
    match done {
        Ok((Received::Queued { .. }, _)) => {
            crate::features::inbound::wake(&s.fleet);
            StatusCode::OK.into_response()
        }
        Ok(_) => StatusCode::OK.into_response(),
        // No 200: Slack retries, and the event is not lost.
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}
