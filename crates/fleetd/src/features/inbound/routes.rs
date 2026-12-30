//! `GET /v1/inbound` and `POST /v1/inbound/ack` (`fleetd/chat.md`,
//! "Inbound queue"). The caller is the agent: each gets only its own rows.

use std::collections::BTreeMap;
use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use daffy_core::fleet::FleetError;
use daffy_core::fleet::inbound::{self as queue, Ack, Batch, MAX_ITEMS};
use serde::Deserialize;
use serde_json::json;

use crate::features::definitions::unknown;
use crate::fleet::error_body;
use crate::http::{Caller, error};
use crate::{Fleet, blocking};

/// The longest a poll waits: under the proxy's idle timeout.
const MAX_WAIT: Duration = Duration::from_secs(300);

#[derive(Deserialize)]
pub(super) struct Wait {
    #[serde(default)]
    wait: u64,
}

pub(super) async fn poll(
    State(fleet): State<Fleet>,
    Caller(agent): Caller,
    Query(q): Query<Wait>,
) -> Response {
    if let Some(refused) = unknown(&fleet, &agent).await {
        return refused;
    }
    let agent = agent.as_str().to_owned();
    let wake = super::shared(&fleet);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(q.wait).min(MAX_WAIT);
    loop {
        // Enabled before the read, so an enqueue after it still wakes us.
        let woken = wake.0.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        let (a, handle) = (agent.clone(), fleet.clone());
        let read = blocking(move || batch(&handle, &a).map_err(|e| error_body(&e))).await;
        match read {
            Ok(batch) if !batch.items.is_empty() => return Json(batch).into_response(),
            Ok(_) => {}
            Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, &e),
        }
        if !fleet.wait(deadline, woken).await {
            return StatusCode::NO_CONTENT.into_response();
        }
    }
}

pub(super) async fn ack(
    State(fleet): State<Fleet>,
    Caller(agent): Caller,
    Json(body): Json<Ack>,
) -> Response {
    if let Some(refused) = unknown(&fleet, &agent).await {
        return refused;
    }
    let agent = agent.as_str().to_owned();
    let acked = blocking(move || {
        fleet
            .write(|db| db.transaction(|tx| queue::ack(tx.db(), &agent, &body.ids)))
            .map_err(|e| error_body(&e))
    })
    .await;
    match acked {
        Ok(n) => Json(json!({"acked": n})).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

/// `agent`'s waiting rows and the bots it knows, on a connection of its own,
/// so a poll never waits for the writer.
fn batch(fleet: &Fleet, agent: &str) -> Result<Batch, FleetError> {
    let db = fleet.reader()?;
    let items = queue::pending(db.db(), agent, MAX_ITEMS)?;
    Ok(Batch { items, agents: bots() })
}

/// Each registered bot's user id → its agent. No channel registers bots
/// through fleetd any more, so the map is always empty and a poll reads no
/// `slack_*` table, whether or not an old `fleet.db` has one.
fn bots() -> BTreeMap<String, String> {
    BTreeMap::new()
}
