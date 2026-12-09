//! The `slack` feature (`fleetd/slack.md`, P11): each agent's Slack app,
//! Slack's events for all of them, and the inbound queue agents poll.
//!
//! - Public port: `POST /slack/events/<agent>` (`events`) and
//!   `GET /slack/oauth` (`install`).
//! - Agent routes: `GET /v1/inbound`, `POST /v1/inbound/ack` (`inbound`).
//! - Socket ops: `slack_config_token`, `slack_add`, `slack_wait`,
//!   `slack_status` (`install`).
//!
//! The rules (signatures, "Addressed", manifests, tables) are
//! `daffy_core::slack`'s; this module is the IO around them. fleetd never
//! posts to Slack, and the bot token lives only in memory between the
//! install and its registration in exe.dev. Install links and outcomes
//! are rows (`slack_links`, `slack_installs`), so a restart loses none.

mod api;
mod events;
mod inbound;
mod install;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::Router;
use axum::routing::{get, post};
use daffy_core::Timestamp;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::{FleetDb, FleetError, FleetTx};
use daffy_core::slack::tables;
use tokio::sync::watch;

use self::api::Api;
use crate::exe_api::ExeApi;
use crate::fleet::error_body;
use crate::{Feature, Fleet, Parts, blocking, no_recover};

pub const FEATURE: Feature = Feature { schema: tables::SCHEMA, recover: no_recover, mount };

/// The window of the bad signature count (`fleetd/slack.md`, "Failures").
const BAD_WINDOW: Duration = Duration::from_mins(10);
/// The bad signature in [`BAD_WINDOW`] that raises `slack_bad_signature`.
const BAD_ALERT: usize = 10;

/// The feature's state, shared by its routes and ops.
struct Slack {
    fleet: Fleet,
    api: Api,
    exe: ExeApi,
    /// Agents whose `slack_add` is in `apps.manifest.create`: Slack checks
    /// their `request_url` before fleetd has the signing secret.
    creating: Mutex<BTreeSet<String>>,
    /// Changes after each install outcome is stored: wakes `slack_wait`.
    ended: watch::Sender<()>,
    /// Times of bad signatures in the last [`BAD_WINDOW`], per agent.
    bad: Mutex<BTreeMap<String, Vec<Timestamp>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Slack {
    fn new(fleet: &Fleet) -> Self {
        let settings = fleet.settings();
        Self {
            api: Api::new(&settings.slack_url),
            exe: ExeApi::new(&settings.exe_api_url),
            fleet: fleet.clone(),
            creating: Mutex::default(),
            ended: watch::channel(()).0,
            bad: Mutex::default(),
        }
    }

    fn now(&self) -> Timestamp {
        self.fleet.clock().now()
    }

    /// `f` in one transaction on the writer, off the async threads.
    async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut FleetTx<'_>) -> Result<T, FleetError> + Send + 'static,
    ) -> Result<T, ErrorBody> {
        let fleet = self.fleet.clone();
        blocking(move || fleet.write(|db| db.transaction(f)).map_err(|e| error_body(&e))).await
    }

    /// `f` on a connection of its own, so a read never waits for the writer.
    async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&FleetDb) -> Result<T, FleetError> + Send + 'static,
    ) -> Result<T, ErrorBody> {
        let fleet = self.fleet.clone();
        blocking(move || fleet.reader().and_then(|db| f(&db)).map_err(|e| error_body(&e))).await
    }

    /// Counts a bad signature for `agent`; returns the count in the window.
    fn bad_signature(&self, agent: &str, now: Timestamp) -> usize {
        let mut bad = lock(&self.bad);
        let times = bad.entry(agent.to_owned()).or_default();
        times.retain(|t| now.saturating_since(*t) < BAD_WINDOW);
        times.push(now);
        times.len()
    }

    /// Bad signatures for `agent` in the window that ends at `now`.
    fn bad_signatures(&self, agent: &str, now: Timestamp) -> usize {
        lock(&self.bad)
            .get(agent)
            .map_or(0, |t| t.iter().filter(|t| now.saturating_since(**t) < BAD_WINDOW).count())
    }
}

fn mount(fleet: &Fleet) -> Parts {
    let slack = Arc::new(Slack::new(fleet));
    let public = Router::new()
        .route("/slack/events/{agent}", post(events::receive))
        .route("/slack/oauth", get(install::oauth))
        .with_state(slack.clone());
    let agent = Router::new()
        .route("/inbound", get(inbound::poll))
        .route("/inbound/ack", post(inbound::ack))
        .with_state(slack.clone());
    let (config, add, wait, status) = (slack.clone(), slack.clone(), slack.clone(), slack);
    Parts::new()
        .public(public)
        .agent(agent)
        .op("slack_config_token", move |v| install::config_token(config.clone(), v))
        .op("slack_add", move |v| install::add(add.clone(), v))
        .op("slack_wait", move |v| install::wait(wait.clone(), v))
        .op("slack_status", move |_| install::status(status.clone()))
}
