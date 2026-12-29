//! The inbound task every channel that receives through fleetd shares
//! (`agentd/channels/`, "Inbound"): long-poll fleetd's queue, receive each
//! item, then ack it. A crash between the receive and the ack gets the item
//! again; its dedupe key drops it.
//!
//! The queue holds the families of the fleet's channels (`slack` now, chat
//! next), the `dashboard` family (`fleetd/dashboard.md`, "The dashboard
//! channel") and `procedure` notices of runs that ended
//! (`fleetd/procedures.md`, "Notify"). The task builds and receives the
//! `dashboard` and `procedure` items itself; a channel gives its own family
//! and the item of one of its rows ([`Dispatch`]). Each item is received as
//! is, also when the definition does not enable its family. The task runs
//! for every agent with `--fleetd`, so an agent with no channel at all
//! still gets its `procedure` notices. An item of a family this binary does
//! not know is acked unread: left in the queue it would come back at once
//! on every poll.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use daffy_core::Timestamp;
use daffy_core::channels::{Downtime, InboxHandle};
use daffy_core::fleet::dashboard_channel;
use daffy_core::fleet::inbound::{self as queue, Ack, Batch, Item};
use daffy_core::fleet::procedures::notify;
use daffy_core::log::payloads::{AlertRaised, InboxItem};
use serde_json::json;

const FIRST_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_mins(1);
/// The time a poll may take past its `wait`.
const GRACE: Duration = Duration::from_secs(30);

/// A channel's settings at one poll, from its last definition boundary.
pub(super) struct Timing {
    /// `definition.sync_wait`: the poll's `?wait`.
    pub wait: Duration,
    /// `channels.down_alert`: how long a failure is down before it alerts.
    pub down_alert: Duration,
    /// The queue's families in `channels.enabled`, in the channel's own
    /// order; the first names a `channel_down` alert.
    pub enabled: Vec<&'static str>,
}

/// What the shared inbound task asks of a channel.
pub(super) trait Dispatch: Send + Sync {
    /// The family of this channel's own rows (`slack`).
    fn family(&self) -> &'static str;

    /// Its settings, as of the last boundary.
    fn timing(&self) -> Timing;

    /// The client the polls and acks use.
    fn http(&self) -> &reqwest::Client;

    /// Now, on the agent's clock.
    fn now(&self) -> Timestamp;

    /// Raises an alert in the agent's log (`channel_down`).
    fn alert(&self, alert: &AlertRaised);

    /// The item of one of this channel's rows, `None` when the row makes
    /// none: it is then acked unread.
    ///
    /// # Errors
    ///
    /// The text of a failure the poll retries (the row stays unacked).
    fn item(
        &self,
        it: &Item,
        agents: &BTreeMap<String, String>,
    ) -> impl Future<Output = Result<Option<InboxItem>, String>> + Send;
}

/// Polls `fleetd` until the task is aborted: each poll's items received and
/// acked, and the failures backed off, the channel alerted once it is down
/// for its `down_alert`.
pub(super) async fn run<D: Dispatch>(d: &D, fleetd: &str, inbox: Arc<dyn InboxHandle>) {
    let mut backoff = FIRST_BACKOFF;
    let mut down = Downtime::default();
    loop {
        match poll(d, fleetd, &inbox).await {
            Ok(()) => {
                down.up();
                backoff = FIRST_BACKOFF;
            }
            Err(e) => {
                let now = d.now();
                down.down(now, &e);
                let timing = d.timing();
                // No channel of the queue enabled: no channel is down.
                if let Some(family) = timing.enabled.first().copied()
                    && let Some(alert) = down.check(family, now, timing.down_alert)
                {
                    d.alert(&alert);
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

/// One poll: its items received and acked.
async fn poll<D: Dispatch>(
    d: &D,
    fleetd: &str,
    inbox: &Arc<dyn InboxHandle>,
) -> Result<(), String> {
    let wait = d.timing().wait;
    let url = format!("{fleetd}/v1/inbound?wait={}", wait.as_secs());
    let res = d
        .http()
        .get(url)
        .timeout(wait + GRACE)
        .send()
        .await
        .map_err(|e| format!("cannot reach fleetd: {}", e.without_url()))?;
    let status = res.status().as_u16();
    if status == 204 {
        return Ok(());
    }
    let body = res.text().await.map_err(|e| e.to_string())?;
    if status != 200 {
        return Err(queue::answered("the poll", status, &body));
    }
    let batch: Batch = serde_json::from_str(&body).map_err(|e| format!("fleetd's batch: {e}"))?;
    let mut acked = Vec::new();
    let mut failed = None;
    for it in &batch.items {
        match item(d, it, &batch.agents).await {
            Ok(Some(received)) => match receive(inbox, received).await {
                Ok(()) => acked.push(it.id),
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            },
            Ok(None) => acked.push(it.id),
            Err(e) => {
                failed = Some(e);
                break;
            }
        }
    }
    if !acked.is_empty() {
        ack(d, fleetd, acked).await?;
    }
    failed.map_or(Ok(()), Err)
}

/// The item of `it`, built by its family's rules: the channel's own, the
/// dashboard's, or a procedure's notice. `None`: the row makes no item, so
/// it is acked unread.
async fn item<D: Dispatch>(
    d: &D,
    it: &Item,
    agents: &BTreeMap<String, String>,
) -> Result<Option<InboxItem>, String> {
    let family = it.family.as_str();
    if family == d.family() {
        return d.item(it, agents).await;
    }
    if family == dashboard_channel::FAMILY {
        return Ok(dashboard_channel::item(&it.event).ok());
    }
    if family == notify::FAMILY {
        return Ok(notify::item(&it.event).ok());
    }
    Ok(None)
}

/// Receives `item` through the inbox handle: the channel's one receipt
/// (R15: the ack follows only after it is in the agent's log).
async fn receive(inbox: &Arc<dyn InboxHandle>, item: InboxItem) -> Result<(), String> {
    let inbox = inbox.clone();
    tokio::task::spawn_blocking(move || inbox.receive(item))
        .await
        .map_err(|e| e.to_string())?
        .map(drop)
        .map_err(|e| format!("the inbox did not take the item: {e}"))
}

async fn ack<D: Dispatch>(d: &D, fleetd: &str, ids: Vec<i64>) -> Result<(), String> {
    let url = format!("{fleetd}/v1/inbound/ack");
    let body = json!(Ack { ids }).to_string();
    let res = d
        .http()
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
    Err(queue::answered("the ack", status, &body))
}
