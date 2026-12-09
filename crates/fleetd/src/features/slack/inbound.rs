//! `GET /v1/inbound` and `POST /v1/inbound/ack` (`fleetd/slack.md`,
//! "Inbound queue"). The caller is the agent: each gets only its own rows.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use daffy_core::fleet::inbound::{self, Ack, Batch, MAX_ITEMS};
use daffy_core::slack::tables;
use serde::Deserialize;
use serde_json::json;

use super::Slack;
use crate::features::definitions::unknown;
use crate::http::{Caller, error};

/// The longest a poll waits: under the proxy's idle timeout.
const MAX_WAIT: Duration = Duration::from_secs(300);

#[derive(Deserialize)]
pub(super) struct Wait {
    #[serde(default)]
    wait: u64,
}

pub(super) async fn poll(
    State(s): State<Arc<Slack>>,
    Caller(agent): Caller,
    Query(q): Query<Wait>,
) -> Response {
    if let Some(refused) = unknown(&s.fleet, &agent).await {
        return refused;
    }
    let agent = agent.as_str().to_owned();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(q.wait).min(MAX_WAIT);
    loop {
        // Enabled before the read, so an enqueue after it still wakes us.
        let woken = s.fleet.queued().notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        let a = agent.clone();
        let read = s
            .read(move |db| {
                let items = inbound::pending(db.db(), &a, MAX_ITEMS)?;
                let agents =
                    if items.is_empty() { BTreeMap::default() } else { tables::bots(db.db())? };
                Ok(Batch { items, agents })
            })
            .await;
        match read {
            Ok(batch) if !batch.items.is_empty() => return Json(batch).into_response(),
            Ok(_) => {}
            Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, &e),
        }
        if !s.fleet.wait(deadline, woken).await {
            return StatusCode::NO_CONTENT.into_response();
        }
    }
}

pub(super) async fn ack(
    State(s): State<Arc<Slack>>,
    Caller(agent): Caller,
    Json(body): Json<Ack>,
) -> Response {
    if let Some(refused) = unknown(&s.fleet, &agent).await {
        return refused;
    }
    let agent = agent.as_str().to_owned();
    match s.write(move |tx| inbound::ack(tx.db(), &agent, &body.ids)).await {
        Ok(n) => Json(json!({"acked": n})).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}
