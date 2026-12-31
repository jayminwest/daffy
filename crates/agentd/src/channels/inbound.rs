//! The inbound task every channel that receives through fleetd shares
//! (`agentd/channels/`, "Inbound"): long-poll fleetd's queue, receive each
//! item, then ack it. A crash between the receive and the ack gets the item
//! again; its dedupe key drops it.
//!
//! The queue holds the families of the fleet's channels (the `web`
//! channel's rows), the `dashboard` family (`fleetd/dashboard.md`, "The
//! dashboard channel") and `procedure` notices of runs that ended
//! (`fleetd/procedures.md`, "Notify"). One [`Inbound`]
//! per agent polls it for every adapter that registered a [`Handler`]: a
//! channel gives the families of its own rows and the item of one of them
//! ([`Handler::item`]). The dispatcher builds the `dashboard` and
//! `procedure` items itself. Each item is received as is, also when the
//! definition does not enable its family. The task runs for every agent
//! with `--fleetd`, so an agent with no channel at all still gets its
//! `procedure` notices. An item of a family this binary does not know is
//! acked unread: left in the queue it would come back at once on every
//! poll.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, Weak};
use std::time::Duration;

use daffy_core::channels::{Downtime, InboxHandle};
use daffy_core::definition::Definition;
use daffy_core::fleet::chat;
use daffy_core::fleet::dashboard_channel;
use daffy_core::fleet::inbound::{self as queue, Ack, Batch, Item};
use daffy_core::fleet::procedures::notify;
use daffy_core::log::payloads::{AlertRaised, InboxItem};
use daffy_core::{Clock, Timestamp};
use serde_json::json;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

use crate::machine_auth::{self, MachineSigner};

const FIRST_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_mins(1);
/// The time a poll may take past its `wait`.
const GRACE: Duration = Duration::from_secs(30);

/// Raises an alert in the agent's log (`channel_down`).
pub(crate) type Alert = Arc<dyn Fn(&AlertRaised) + Send + Sync>;

/// What every call answers when the `fleetd` integration is not attached
/// (`agentd/channels/web.md`, "Failures"): the edge answers 404 for it.
pub(crate) const NO_INTEGRATION: &str = "no fleetd integration for this VM. It is attached by \
     tag:daffy-agent (agentd/vm.md, \"Integrations\").";

/// The queue's families: the channels' and the dashboard's.
const QUEUE_FAMILIES: [&str; 2] = [chat::FAMILY, dashboard_channel::FAMILY];

/// The dispatcher's settings at one poll, from its last definition boundary.
#[derive(Debug, Clone)]
pub(crate) struct Timing {
    /// `definition.sync_wait`: the poll's `?wait`.
    pub wait: Duration,
    /// `channels.down_alert`: how long a failure is down before it alerts.
    pub down_alert: Duration,
    /// The queue's families in `channels.enabled`, in [`QUEUE_FAMILIES`]
    /// order; the first names a `channel_down` alert.
    pub enabled: Vec<&'static str>,
}

impl Timing {
    fn of(def: &Definition) -> Self {
        Self {
            wait: def.definition.sync_wait,
            down_alert: def.channels.down_alert,
            enabled: QUEUE_FAMILIES
                .into_iter()
                .filter(|f| def.channels.enabled.iter().any(|e| e == f))
                .collect(),
        }
    }
}

/// The future returned by [`Handler::item`].
pub(crate) type ItemFut<'a> =
    Pin<Box<dyn Future<Output = Result<Option<InboxItem>, String>> + Send + 'a>>;

/// A channel's inbound side: the queue rows of its families.
pub(crate) trait Handler: Send + Sync {
    /// The families of the queue's rows this handler builds items for: its
    /// own family and, for `web`, `chat` (`fleetd/chat.md`, "Inbound
    /// queue").
    fn families(&self) -> &'static [&'static str];

    /// The item of one of its rows, `None` when the row makes none: it is
    /// then acked unread.
    ///
    /// # Errors
    ///
    /// The text of a failure the poll retries (the row stays unacked).
    fn item<'a>(&'a self, it: &'a Item, agents: &'a BTreeMap<String, String>) -> ItemFut<'a>;
}

/// One agent's shared inbound task: the poll, the ack, the backoff and the
/// `channel_down` alert, and every handler that registered with it.
pub(crate) struct Inbound {
    fleetd: Option<String>,
    http: reqwest::Client,
    clock: Arc<dyn Clock>,
    alert: Alert,
    runtime: Handle,
    /// Signs fleetd `:8081` calls when `--machine-key` is set.
    signer: Option<MachineSigner>,
    handlers: RwLock<Vec<Arc<dyn Handler>>>,
    settings: RwLock<Timing>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Inbound {
    /// The shared inbound task for `fleetd` (`--fleetd`, its trailing `/`
    /// dropped); `None`: no inbound, and [`Inbound::start`] gives `false`.
    pub(crate) fn new(
        fleetd: Option<String>,
        alert: Alert,
        clock: Arc<dyn Clock>,
        runtime: Handle,
        def: &Definition,
    ) -> Self {
        Self {
            fleetd: fleetd.map(|u| u.trim_end_matches('/').to_owned()),
            http: reqwest::Client::new(),
            clock,
            alert,
            runtime,
            signer: None,
            handlers: RwLock::default(),
            settings: RwLock::new(Timing::of(def)),
            task: Mutex::default(),
        }
    }

    /// Sets the machine signer for fleetd's `:8081` plane.
    #[must_use]
    pub(crate) fn with_signer(mut self, signer: Option<MachineSigner>) -> Self {
        self.signer = signer;
        self
    }

    /// The machine signer for fleetd calls, when `--machine-key` is set.
    pub(crate) fn signer(&self) -> Option<&MachineSigner> {
        self.signer.as_ref()
    }

    /// The fleetd base URL; `None` when agentd has no `--fleetd`.
    pub(crate) fn fleetd(&self) -> Option<&str> {
        self.fleetd.as_deref()
    }

    /// Registers `handler` for the rows of its families.
    pub(crate) fn add(&self, handler: Arc<dyn Handler>) {
        write(&self.handlers).push(handler);
    }

    /// Takes the inbound fields of the definition loaded at a boundary.
    pub(crate) fn load(&self, def: &Definition) {
        *write(&self.settings) = Timing::of(def);
    }

    /// Starts the task unless it runs. `false`: agentd has no `--fleetd`, so
    /// nothing comes in.
    pub(crate) fn start(self: &Arc<Self>, inbox: Arc<dyn InboxHandle>) -> bool {
        let Some(fleetd) = self.fleetd.clone() else { return false };
        let mut task = lock(&self.task);
        if task.is_none() {
            let me = Arc::downgrade(self);
            *task = Some(self.runtime.spawn(run(me, fleetd, inbox)));
        }
        true
    }

    fn timing(&self) -> Timing {
        read(&self.settings)
    }

    fn now(&self) -> Timestamp {
        self.clock.now()
    }

    fn alert(&self, alert: &AlertRaised) {
        (self.alert)(alert);
    }

    /// The item of `it`, built by its family's rules: a handler's, the
    /// dashboard's, or a procedure's notice. `None`: the row makes no item,
    /// so it is acked unread.
    async fn item(
        &self,
        it: &Item,
        agents: &BTreeMap<String, String>,
    ) -> Result<Option<InboxItem>, String> {
        let family = it.family.as_str();
        let handler = read(&self.handlers).into_iter().find(|h| h.families().contains(&family));
        if let Some(handler) = handler {
            return handler.item(it, agents).await;
        }
        if family == dashboard_channel::FAMILY {
            return Ok(dashboard_channel::item(&it.event).ok());
        }
        if family == notify::FAMILY {
            return Ok(notify::item(&it.event).ok());
        }
        Ok(None)
    }
}

impl Drop for Inbound {
    fn drop(&mut self) {
        if let Some(task) = lock(&self.task).take() {
            task.abort();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn read<T: Clone>(m: &RwLock<T>) -> T {
    match m.read() {
        Ok(g) => g.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

fn write<T>(m: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    m.write().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Polls `fleetd` until the dispatcher is gone or the task is aborted:
/// each poll's items received and acked, and the failures backed off, the
/// channel alerted once it is down for its `down_alert`. Holds the
/// dispatcher only while a poll runs, so dropping every adapter stops it.
async fn run(d: Weak<Inbound>, fleetd: String, inbox: Arc<dyn InboxHandle>) {
    let mut backoff = FIRST_BACKOFF;
    let mut down = Downtime::default();
    loop {
        let Some(d) = d.upgrade() else { return };
        let wait = match poll(&d, &fleetd, &inbox).await {
            Ok(()) => {
                down.up();
                backoff = FIRST_BACKOFF;
                None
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
                let wait = backoff;
                backoff = (backoff * 2).min(MAX_BACKOFF);
                Some(wait)
            }
        };
        drop(d);
        if let Some(wait) = wait {
            tokio::time::sleep(wait).await;
        }
    }
}

/// One poll: its items received and acked.
async fn poll(d: &Inbound, fleetd: &str, inbox: &Arc<dyn InboxHandle>) -> Result<(), String> {
    let wait = d.timing().wait;
    let url = format!("{fleetd}/v1/inbound?wait={}", wait.as_secs());
    let req = d.http.get(url.as_str()).timeout(wait + GRACE);
    let req = machine_auth::sign(d.signer.as_ref(), req, &reqwest::Method::GET, &url, b"")
        .map_err(|e| e.to_string())?;
    let res = req
        .send()
        .await
        .map_err(|e| format!("cannot reach fleetd: {}", e.without_url()))?;
    let status = res.status().as_u16();
    if status == 204 {
        return Ok(());
    }
    let body = res.text().await.map_err(|e| e.to_string())?;
    if status == 404 {
        return Err(NO_INTEGRATION.to_owned());
    }
    if status != 200 {
        return Err(queue::answered("the poll", status, &body));
    }
    let batch: Batch = serde_json::from_str(&body).map_err(|e| format!("fleetd's batch: {e}"))?;
    let mut acked = Vec::new();
    let mut failed = None;
    for it in &batch.items {
        match d.item(it, &batch.agents).await {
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

async fn ack(d: &Inbound, fleetd: &str, ids: Vec<i64>) -> Result<(), String> {
    let url = format!("{fleetd}/v1/inbound/ack");
    let body = json!(Ack { ids }).to_string();
    let req = d.http.post(url.as_str()).header("content-type", "application/json");
    let req = machine_auth::sign(
        d.signer.as_ref(),
        req,
        &reqwest::Method::POST,
        &url,
        body.as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    let res = req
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
