//! The inbound task (`agentd/channels/slack.md`, "Inbound"): long-poll
//! fleetd's queue, receive each item, then ack it. A crash between the
//! receive and the ack gets the item again; its dedupe key drops it.
//!
//! The queue holds `slack` and `dashboard` items (`fleetd/dashboard.md`,
//! "The dashboard channel"), and `procedure` notices of runs that ended
//! (`fleetd/procedures.md`, "Notify"). Each item is built by the rules of its family
//! and received as is, also when the definition does not enable its family.
//! The task runs for every agent with `--fleetd`, so an agent with neither
//! channel still gets its `procedure` notices.
//! An item of any other family is acked unread: this binary never builds
//! it, and left in the queue it would come back at once on every poll.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use daffy_core::channels::{Downtime, InboxHandle};
use daffy_core::fleet::dashboard_channel;
use daffy_core::fleet::inbound::{self, Ack, Batch, Item};
use daffy_core::fleet::procedures::notify;
use daffy_core::log::payloads::InboxItem;
use daffy_core::slack::{FAMILY, item, mentions};
use serde_json::json;

use super::Inner;

const FIRST_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_mins(1);
/// The time a poll may take past its `wait`.
const SLACK: Duration = Duration::from_secs(30);

/// Polls fleetd at `fleetd` until the task is aborted, and beside the
/// polls learns the bot user id: a slow Slack never delays a poll.
pub(super) async fn run(inner: Arc<Inner>, fleetd: String, inbox: Arc<dyn InboxHandle>) {
    tokio::join!(learn_bot(&inner), polls(&inner, &fleetd, &inbox));
}

async fn polls(inner: &Inner, fleetd: &str, inbox: &Arc<dyn InboxHandle>) {
    let mut backoff = FIRST_BACKOFF;
    let mut down = Downtime::default();
    loop {
        match poll(inner, fleetd, inbox).await {
            Ok(()) => {
                down.up();
                backoff = FIRST_BACKOFF;
            }
            Err(e) => {
                let now = inner.now();
                down.down(now, &e);
                let settings = inner.settings();
                // No channel of the queue enabled: no channel is down.
                if let Some(family) = settings.inbound.first().copied()
                    && let Some(alert) = down.check(family, now, settings.down_alert)
                {
                    (inner.config.alert)(&alert);
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

/// One poll: its items received and acked.
async fn poll(inner: &Inner, fleetd: &str, inbox: &Arc<dyn InboxHandle>) -> Result<(), String> {
    let wait = inner.settings().wait;
    let url = format!("{fleetd}/v1/inbound?wait={}", wait.as_secs());
    let res = inner
        .http
        .get(url)
        .timeout(wait + SLACK)
        .send()
        .await
        .map_err(|e| format!("cannot reach fleetd: {}", e.without_url()))?;
    let status = res.status().as_u16();
    if status == 204 {
        return Ok(());
    }
    let body = res.text().await.map_err(|e| e.to_string())?;
    if status != 200 {
        return Err(inbound::answered("the poll", status, &body));
    }
    let batch: Batch = serde_json::from_str(&body).map_err(|e| format!("fleetd's batch: {e}"))?;
    let mut acked = Vec::new();
    let mut failed = None;
    for it in &batch.items {
        let received = match it.family.as_str() {
            FAMILY => receive(inner, inbox, it, &batch.agents).await,
            dashboard_channel::FAMILY => {
                receive_item(inbox, dashboard_channel::item(&it.event)).await
            }
            notify::FAMILY => receive_item(inbox, notify::item(&it.event)).await,
            // No family of this binary: it never will be one.
            _ => Ok(()),
        };
        match received {
            Ok(()) => acked.push(it.id),
            Err(e) => {
                failed = Some(e);
                break;
            }
        }
    }
    if !acked.is_empty() {
        ack(inner, fleetd, acked).await?;
    }
    failed.map_or(Ok(()), Err)
}

/// The adapter's own bot user id: `auth.test` through the `slack-<agent>`
/// integration, whose `user_id` it is. A failure (no integration yet,
/// Slack down) is tried again with the polls' backoff. While the definition
/// does not enable `slack` (the task runs for `dashboard`), it waits.
async fn learn_bot(inner: &Inner) {
    let mut backoff = FIRST_BACKOFF;
    loop {
        if inner.settings().slack()
            && let Ok(v) = inner.web.call("auth.test", &[]).await
            && let Some(id) = v["user_id"].as_str().filter(|s| !s.is_empty())
        {
            *inner.bot.write().unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(id.to_owned());
            return;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

/// Builds the Slack item, with the names it mentions, and receives it.
async fn receive(
    inner: &Inner,
    inbox: &Arc<dyn InboxHandle>,
    it: &Item,
    agents: &BTreeMap<String, String>,
) -> Result<(), String> {
    let mut names = BTreeMap::new();
    let text = it.event["text"].as_str().unwrap_or_default();
    let user = it.event["user"].as_str().map(str::to_owned);
    for id in user.into_iter().chain(mentions(text)) {
        if !agents.contains_key(&id)
            && !names.contains_key(&id)
            && let Some(n) = inner.name(&id).await
        {
            names.insert(id, n);
        }
    }
    receive_item(inbox, item(&it.event, agents, &names)).await
}

/// Receives `item`. An event that makes no item is acked too: it never
/// will.
async fn receive_item(
    inbox: &Arc<dyn InboxHandle>,
    item: Result<InboxItem, String>,
) -> Result<(), String> {
    let Ok(item) = item else { return Ok(()) };
    let inbox = inbox.clone();
    tokio::task::spawn_blocking(move || inbox.receive(item))
        .await
        .map_err(|e| e.to_string())?
        .map(drop)
        .map_err(|e| format!("the inbox did not take the item: {e}"))
}

async fn ack(inner: &Inner, fleetd: &str, ids: Vec<i64>) -> Result<(), String> {
    let url = format!("{fleetd}/v1/inbound/ack");
    let body = json!(Ack { ids }).to_string();
    let res = inner
        .http
        .post(url)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| format!("cannot reach fleetd: {}", e.without_url()))?;
    if res.status().is_success() {
        return Ok(());
    }
    let status = res.status().as_u16();
    let body = res.text().await.map_err(|e| e.to_string())?;
    Err(inbound::answered("the ack", status, &body))
}
