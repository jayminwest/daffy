//! Supervision (`fleetd/supervision.md`): the commands to agentd, the
//! kill switch, holds, each agent's status and the alerts to the operator.
//! The rules and rows are `daffy_core::fleet::supervision`; this module is
//! their IO.
//!
//! - Agent routes: `GET /v1/control?after&wait` (the long-poll: 200 the
//!   unacked commands, 204 at `wait`) and `POST /v1/control/ack {id, seq}`,
//!   of the agent or of the subagent that `x-daffy-agent` names.
//! - Ops: `fleet_status`, `fleet_kill`, `fleet_unkill`, `fleet_hold`,
//!   `fleet_release`, `fleet_command`, `fleet_alerts`, `fleet_ack`,
//!   `fleet_log` (`ops`);
//!   `fleet_stop`, `fleet_start` (`stops`: kill and start one agent).
//!   `fleet_budget` is the proxy's.
//! - Tasks: the watch (`watch`: replica alerts, VM poll, unit probes,
//!   `agent_down`), the pusher (`push`: every `alert` row to `notify`) and
//!   the disk check (`disk`: `disk_low` on the fleet VM).
//!
//! [`raise`] is the alert path of other features: one `alert` row, which
//! the pusher sends. [`view`] is one agent's status and view for the
//! dashboard, and [`note_exe_api`] another feature's call of
//! `daffy-exe-api`: the watch's own path, so an outage on the files page
//! raises `exe_api_down` too. The feature also mounts the dashboard's
//! action routes (`features::dashboard::actions`) with a [`Control`] (of
//! [`Sup::of`]), so a kill from the page goes through the same
//! `daffy-exe-api` handle and wakes the same long-polls as `daffy fleet`.

mod disk;
mod ops;
mod push;
mod stops;
mod watch;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::extract::{Json, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use daffy_core::children::Kind;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::supervision::{self as sup, Unit, alerts};
use daffy_core::fleet::{Actor, AgentName, FleetDb};
use daffy_core::{Seq, Timestamp};
use serde::Deserialize;
use tokio::time::Instant;

use super::definitions::{self, MAX_WAIT};
use crate::exe_api::ExeApi;
use crate::fleet::error_body;
use crate::http::{Caller, error};
use crate::notify::Notify;
use crate::vm_driver::Driver;
use crate::{Feature, Fleet, Parts, attribution, blocking, no_recover};
pub(crate) use watch::View;

pub const FEATURE: Feature = Feature { schema: sup::SCHEMA, recover: no_recover, mount };

/// How often a control long-poll looks for a command another feature
/// queued (the proxy's budget `resume`); this feature's own ops wake it.
const POLL: Duration = Duration::from_millis(250);

/// What fleetd learned about each agent since it started: not in the DB,
/// because a restart learns it again within `vm_poll`.
#[derive(Default)]
struct Seen {
    /// The last `ls --json`; `None` before the first answer.
    vms: Option<BTreeMap<String, String>>,
    /// `daffy-exe-api` failed its last call (one alert per outage).
    exe_down: bool,
    /// Each agent's last request on any route of this feature.
    contact: HashMap<String, Timestamp>,
    /// Each silent agent's unit probes.
    probes: HashMap<String, Probe>,
    /// Agents with an open `agent_down` episode.
    down: BTreeSet<String>,
    /// Agents whose `agent_down` waits folded under a fleet outage alert
    /// (daffy-3666cd).
    folded: BTreeSet<String>,
}

struct Probe {
    at: Timestamp,
    unit: Unit,
    /// `(time, NRestarts)` within `silent_after`, oldest first.
    samples: Vec<(Timestamp, u32)>,
}

#[derive(Clone)]
pub(crate) struct Sup {
    fleet: Fleet,
    exe: ExeApi,
    /// The configured VM driver (`--vm-driver`): `Aws` or `ExeDev`.
    driver: Arc<Driver>,
    notify: Notify,
    /// fleetd's start: the last contact of an agent not heard from since.
    started: Timestamp,
    /// Wakes control long-polls after an op queued commands.
    queued: Arc<tokio::sync::Notify>,
    seen: Arc<Mutex<Seen>>,
}

/// What every [`Sup`] of one fleetd shares ([`Fleet::shared`]): the
/// feature's handle and the dashboard's see the same VM states and contacts.
struct Shared {
    exe: ExeApi,
    notify: Notify,
    started: Timestamp,
    queued: Arc<tokio::sync::Notify>,
    seen: Arc<Mutex<Seen>>,
}

impl Sup {
    /// This fleetd's supervision: the feature's own handle, and the one
    /// other features take for its status and its actions.
    pub(crate) fn of(fleet: &Fleet) -> Self {
        let shared = fleet.shared(|| {
            let s = fleet.settings();
            Shared {
                exe: ExeApi::new(&s.exe_api_url),
                notify: Notify::new(&s.notify_url),
                started: fleet.clock().now(),
                queued: Arc::default(),
                seen: Arc::default(),
            }
        });
        Self {
            fleet: fleet.clone(),
            exe: shared.exe.clone(),
            driver: fleet.driver().clone(),
            notify: shared.notify.clone(),
            started: shared.started,
            queued: shared.queued.clone(),
            seen: shared.seen.clone(),
        }
    }

    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn contact(&self, agent: &str) {
        let now = self.fleet.clock().now();
        self.seen().contact.insert(agent.to_owned(), now);
    }

    /// A control request of VM `vm` about `who`: only the VM's agent's
    /// own requests are its contact, not a subagent's (daffy-8771).
    fn contact_as(&self, vm: &AgentName, who: &str) {
        if who == vm.as_str() {
            self.contact(vm.as_str());
        }
    }

    /// Records whether `daffy-exe-api` answered a call another feature made
    /// (`ok`), as the watch's own calls do: the first failure of an outage
    /// raises `exe_api_down` once per `supervision.alert_quiet`, and the
    /// first answer after it ends the outage.
    pub(crate) async fn note_exe_api(&self, ok: bool) {
        watch::exe_api(self, ok).await;
    }
}

/// The dashboard's handle on this feature: kill and start one agent
/// (`stops`), and the wake of the control long-polls after a write that
/// queued commands.
#[derive(Clone)]
pub(crate) struct Control(Sup);

impl Control {
    /// Kill agent, as `fleet_stop`.
    ///
    /// # Errors
    ///
    /// As [`stops::stop`].
    pub(crate) async fn stop(
        &self,
        agent: &AgentName,
        by: &Actor,
        reason: &str,
    ) -> Result<bool, ErrorBody> {
        stops::stop(&self.0, agent, by, reason).await
    }

    /// Start agent, as `fleet_start`.
    ///
    /// # Errors
    ///
    /// As [`stops::start`].
    pub(crate) async fn start(
        &self,
        agent: &AgentName,
        by: &Actor,
        reason: &str,
    ) -> Result<bool, ErrorBody> {
        stops::start(&self.0, agent, by, reason).await
    }

    /// Wakes the control long-polls: a write queued commands.
    pub(crate) fn wake(&self) {
        self.0.queued.notify_waiters();
    }
}

fn mount(fleet: &Fleet) -> Parts {
    let sup = Sup::of(fleet);
    let routes = Router::new()
        .route("/control", get(control))
        .route("/control/ack", post(ack))
        .with_state(sup.clone());
    let actions = super::dashboard::actions::routes(fleet, Control(sup.clone()));
    let parts = Parts::new()
        .agent(routes)
        .dashboard(actions)
        .task(watch::run(sup.clone()))
        .task(push::run(sup.clone()))
        .task(disk::run(fleet.clone()));
    ops::parts(parts, &sup)
}

/// `agent`'s status and view, as `fleet_status` answers it, from `db` (a
/// reader): the dashboard's agents table and agent page.
pub(crate) fn view(fleet: &Fleet, db: &FleetDb, agent: &AgentName) -> View {
    watch::view(&Sup::of(fleet), db, agent).0
}

/// What `fleet_status` answers: the fleet with no `agent`, an agent's view,
/// or a child's (a path). For the gateway's built-in `fleet.status`.
///
/// # Errors
///
/// As the op: `not_found`, `invalid`, DB failures.
pub(crate) fn status_of(
    fleet: &Fleet,
    agent: Option<&str>,
) -> Result<serde_json::Value, ErrorBody> {
    ops::status(&Sup::of(fleet), serde_json::json!({ "agent": agent }))
}

/// What `fleet_children` answers for `agent`. For `fleet.children`.
///
/// # Errors
///
/// As the op: `not_found`, `invalid`, DB failures.
pub(crate) fn children_of(fleet: &Fleet, agent: &str) -> Result<serde_json::Value, ErrorBody> {
    ops::children(&Sup::of(fleet), serde_json::json!({ "agent": agent }))
}

/// The alert path of every feature: one `alert` row about `agent`, unless
/// one with this agent and code is newer than `supervision.alert_quiet`.
/// The pusher sends it to `notify`.
pub(crate) async fn raise(fleet: &Fleet, agent: &str, code: &'static str, text: String) {
    let quiet = fleet.settings().alert_quiet;
    raise_every(fleet, Some(agent), code, text, quiet).await;
}

/// As [`raise`], about `agent` or the fleet (`None`), at most once per
/// `quiet`.
pub(crate) async fn raise_every(
    fleet: &Fleet,
    agent: Option<&str>,
    code: &'static str,
    text: String,
    quiet: Duration,
) {
    let (fleet, agent) = (fleet.clone(), agent.map(str::to_owned));
    let _ = blocking(move || {
        fleet
            .write(|db| alerts::raise_quiet(db, agent.as_deref(), code, &text, quiet))
            .map_err(|e| error_body(&e))
    })
    .await;
}

/// Another feature's call of `daffy-exe-api` (`ok`), as the watch's own:
/// the first failure of an outage raises `exe_api_down` once per
/// `supervision.alert_quiet` (`fleetd/supervision.md`, "Failures"). The
/// dashboard's files page notes each call it makes.
pub(crate) async fn note_exe_api(fleet: &Fleet, ok: bool) {
    Sup::of(fleet).note_exe_api(ok).await;
}

#[derive(Deserialize)]
struct ControlQuery {
    #[serde(default)]
    after: u64,
    /// Seconds.
    #[serde(default)]
    wait: u64,
}

/// Whose commands a request of VM `vm` is about (`x-daffy-agent`): the
/// VM's agent, or a subagent's path (daffy-acac). A subsession's path is
/// 404 `not_found`: it takes no command. Any other is 403 `wrong_agent`.
fn whose(vm: &AgentName, headers: &HeaderMap) -> Result<String, Box<Response>> {
    match attribution::path(vm, headers) {
        Ok(p) if p.kind() == Kind::Subsession => {
            let text = format!("{p} is a subsession: it takes no command, only its task");
            let body = ErrorBody::new("not_found", text, None);
            Err(Box::new(error(StatusCode::NOT_FOUND, &body)))
        }
        Ok(p) => Ok(p.to_string()),
        Err(text) => {
            let hint = "agentd sends the path of its own log; report this as a bug".to_owned();
            let body = ErrorBody::new("wrong_agent", text, Some(hint));
            Err(Box::new(error(StatusCode::FORBIDDEN, &body)))
        }
    }
}

/// `GET /v1/control?after=<id>&wait=<seconds>`: the commands not acked
/// yet of the agent or of the subagent that `x-daffy-agent` names, oldest
/// first, once there is one; 204 after `wait` or when a stop starts. Only
/// the VM's agent's own requests are its contact.
async fn control(
    State(s): State<Sup>,
    Caller(agent): Caller,
    headers: HeaderMap,
    Query(q): Query<ControlQuery>,
) -> Response {
    if let Some(refused) = definitions::unknown(&s.fleet, &agent).await {
        return refused;
    }
    let who = match whose(&agent, &headers) {
        Ok(who) => who,
        Err(refused) => return *refused,
    };
    s.contact_as(&agent, &who);
    let deadline = Instant::now() + Duration::from_secs(q.wait).min(MAX_WAIT);
    let answer = loop {
        let queued = s.queued.notified();
        tokio::pin!(queued);
        queued.as_mut().enable();
        let (fleet, who) = (s.fleet.clone(), who.clone());
        let found = blocking(move || {
            let db = fleet.reader().map_err(|e| error_body(&e))?;
            sup::pending(db.db(), &who, q.after).map_err(|e| error_body(&e))
        })
        .await;
        match found {
            Ok(cmds) if !cmds.is_empty() => break Json(cmds).into_response(),
            Ok(_) => {}
            Err(e) => break error(StatusCode::INTERNAL_SERVER_ERROR, &e),
        }
        if Instant::now() >= deadline || s.fleet.stopped() {
            break StatusCode::NO_CONTENT.into_response();
        }
        let tick = deadline.min(Instant::now() + POLL);
        s.fleet.wait(tick, queued).await;
    };
    s.contact_as(&agent, &who);
    answer
}

#[derive(Deserialize)]
struct Ack {
    id: u64,
    seq: Seq,
}

/// `POST /v1/control/ack {id, seq}`: agentd applied command `id`; its
/// effect is the event `seq` of the log that `x-daffy-agent` names. 404
/// for a command not the caller's.
async fn ack(
    State(s): State<Sup>,
    Caller(agent): Caller,
    headers: HeaderMap,
    Json(a): Json<Ack>,
) -> Response {
    if let Some(refused) = definitions::unknown(&s.fleet, &agent).await {
        return refused;
    }
    let who = match whose(&agent, &headers) {
        Ok(who) => who,
        Err(refused) => return *refused,
    };
    s.contact_as(&agent, &who);
    let (fleet, path) = (s.fleet.clone(), who.clone());
    let done = blocking(move || {
        fleet.write(|db| sup::ack(db, &path, a.id, a.seq)).map_err(|e| error_body(&e))
    })
    .await;
    match done {
        Ok(true) => Json(serde_json::json!({})).into_response(),
        Ok(false) => error(
            StatusCode::NOT_FOUND,
            &ErrorBody::new("not_found", format!("{who} has no command {}", a.id), None),
        ),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}
