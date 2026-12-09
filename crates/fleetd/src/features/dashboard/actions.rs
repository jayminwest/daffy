//! The dashboard's actions (`fleetd/dashboard.md`, "Actions"): one `POST`
//! per action. Each calls the core function that `daffy fleet` calls, by
//! the operator's actor ([`User::actor`]: `dashboard:<email>`). Auth has
//! checked the login and the Origin before a handler runs. The forms are
//! in `forms`.
//!
//! - A success answers 303 to the form's `back` (a local path), else to
//!   the page of what the action is on.
//! - A refusal answers 409: the page of what the action is on (Fleet,
//!   the agent's, Alerts), read now, with the error box (what failed, the
//!   values, what to do) under its title, so the operator can act from
//!   there.
//! - An agent not in `agents` answers the 404 page; a failed write of
//!   `fleet.db` the 500 page.
//! - Bulk runs each agent's action in its own transaction, and a refusal
//!   lists each agent with its result.
//!
//! Each handler takes a `post::Post`: the operator and the form.
//!
//! The supervision feature mounts [`routes`] with its [`Control`]: a kill
//! goes through its `daffy-exe-api` handle, and each write wakes its
//! control long-polls.

use axum::Router;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::{MethodRouter, post};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::dashboard::charts::Range;
use daffy_core::fleet::definitions::{self, DefError};
use daffy_core::fleet::supervision::{self as sup, OperatorOp, SupError, acks};
use daffy_core::fleet::{AgentName, FleetDb, FleetError};
use daffy_core::proxy::calls;
use daffy_core::units::Usd;
use daffy_core::{Seq, replica};

use super::post::{Post, conflict, reason_or, see_other};
use super::ui::notice::Line;
use super::{Dash, alert_box, error_box, fleet_page, lists, not_found, overview};
use crate::Fleet;
use crate::features::dashboard::blocking;
use crate::features::supervision::Control;
use crate::fleet::error_body;

#[derive(Clone)]
pub(crate) struct Act {
    dash: Dash,
    control: Control,
}

/// Every action route.
pub(crate) fn routes(fleet: &Fleet, control: Control) -> Router {
    let a = Act { dash: Dash { fleet: fleet.clone() }, control };
    Router::new()
        .route("/fleet/kill", post(kill))
        .route("/fleet/unkill", post(unkill))
        .route("/fleet/budget", post(budget))
        .route("/fleet/bulk", post(bulk))
        .route("/agents/{agent}/hold", agent_route(Op::Hold))
        .route("/agents/{agent}/release", agent_route(Op::Release))
        .route("/agents/{agent}/pause", agent_route(Op::Pause))
        .route("/agents/{agent}/resume", agent_route(Op::Resume))
        .route("/agents/{agent}/compact", agent_route(Op::Compact))
        .route("/agents/{agent}/stop", post(stop))
        .route("/agents/{agent}/start", post(start))
        .route("/agents/{agent}/poisoned/{step}/clear", post(clear))
        .route("/alerts/ack", post(ack))
        .with_state(a)
}

/// Why an action did not happen.
enum No {
    /// The action refused: 409.
    Refused(ErrorBody),
    /// `fleet.db` failed: 500.
    Failed(ErrorBody),
    /// No such agent: 404.
    Unknown,
}

fn refused(code: &str, error: impl Into<String>, hint: impl Into<String>) -> No {
    No::Refused(ErrorBody::new(code, error, Some(hint.into())))
}

/// What an action is on: its default page and its controls.
#[derive(Clone)]
enum On {
    Fleet,
    Agent(AgentName),
    Alerts,
}

impl On {
    fn page(&self) -> String {
        match self {
            Self::Fleet => "/".into(),
            Self::Agent(a) => format!("/agents/{a}"),
            Self::Alerts => "/alerts".into(),
        }
    }
}

/// A [`SupError`] in the dashboard's words: its action is on a page, not a
/// `daffy` command.
fn sup_refusal(e: &SupError) -> ErrorBody {
    let hint = match e {
        SupError::KillSwitch => Some("Turn it off on the Fleet page first.".into()),
        SupError::Held { agent, .. } => Some(format!("Release {agent} first.")),
        SupError::Stopped { agent, .. } => Some(format!("Start {agent} first (Start agent).")),
        SupError::Paused { agent } => {
            Some(format!("Resume {agent} first: agentd compacts only while it runs."))
        }
        SupError::NoAlert { .. } => Some("The Alerts page lists the open alerts.".into()),
        _ => e.hint(),
    };
    ErrorBody::new(e.code(), e.to_string(), hint)
}

fn def_refusal(e: &DefError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint())
}

impl Act {
    /// `f` on the one writer, off the async threads, then a wake of the
    /// long-polls. `f`'s inner `Err` is a refusal.
    async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut FleetDb) -> Result<Result<T, ErrorBody>, FleetError> + Send + 'static,
    ) -> Result<T, No> {
        let fleet = self.dash.fleet.clone();
        match blocking(move || fleet.write(f).map_err(|e| error_body(&e))).await {
            Ok(Ok(t)) => {
                self.control.wake();
                Ok(t)
            }
            Ok(Err(e)) => Err(No::Refused(e)),
            Err(e) => Err(No::Failed(e)),
        }
    }

    /// The agent `name` names, if it is in `agents`.
    async fn agent(&self, name: &str) -> Result<AgentName, No> {
        let name = AgentName::parse(name).map_err(|_| No::Unknown)?;
        let (fleet, n) = (self.dash.fleet.clone(), name.clone());
        let known = blocking(move || {
            let db = fleet.reader().map_err(|e| error_body(&e))?;
            definitions::is_agent(db.db(), &n).map_err(|e| def_refusal(&e))
        })
        .await;
        match known {
            Ok(true) => Ok(name),
            Ok(false) => Err(No::Unknown),
            Err(e) => Err(No::Failed(e)),
        }
    }

    fn replica(&self, agent: &AgentName) -> std::path::PathBuf {
        replica::file(self.dash.fleet.data(), agent.as_str())
    }

    /// 303 to `back` on success, else the refusal, 404 or 500 page.
    async fn answer(&self, p: &Post, on: &On, done: Result<(), No>) -> Response {
        let back = p.back(on.page());
        match done {
            Ok(()) => see_other(&back),
            Err(No::Refused(e)) => self.refused(p, on, &back, &error_box(&e)).await,
            Err(No::Failed(e)) => self.dash.failed(&p.user, &p.headers, &back, &e).await,
            Err(No::Unknown) => not_found(&self.dash.fleet, &p.user, &p.headers, &p.uri).await,
        }
    }

    /// The 409 page: the page of `on`, read now, with `boxes` (HTML) under
    /// its title.
    async fn refused(&self, p: &Post, on: &On, back: &str, boxes: &str) -> Response {
        let title = match on {
            On::Fleet => "Fleet".to_owned(),
            On::Agent(a) => a.to_string(),
            On::Alerts => "Alerts".to_owned(),
        };
        let (fleet, on, top) = (self.dash.fleet.clone(), on.clone(), boxes.to_owned());
        let main = blocking(move || {
            let db = fleet.reader().map_err(|e| error_body(&e))?;
            match &on {
                On::Fleet => fleet_page::main(&fleet, &db, Range::default(), &top),
                On::Agent(a) => overview::main(&fleet, &db, a, Range::default(), &top),
                On::Alerts => lists::alerts_main(&fleet, &db, Range::default(), &top),
            }
        })
        .await;
        conflict(&self.dash, (&p.user, &p.headers), back, &title, boxes, main).await
    }
}

/// `POST /fleet/kill {reason}`: as `daffy fleet kill`.
async fn kill(State(a): State<Act>, p: Post) -> Response {
    let (reason, by) = (p.field("reason"), p.user.actor());
    let done = if reason.is_empty() {
        Err(refused("invalid", "the kill switch needs a reason", "Give a reason, then turn it on."))
    } else {
        a.write(move |db| Ok(Ok(sup::kill(db, &by, &reason)?))).await.map(drop)
    };
    a.answer(&p, &On::Fleet, done).await
}

/// `POST /fleet/unkill`: as `daffy fleet unkill`.
async fn unkill(State(a): State<Act>, p: Post) -> Response {
    let (reason, by) = (reason_or(&p, "cleared from the dashboard"), p.user.actor());
    let done = a.write(move |db| Ok(Ok(sup::unkill(db, &by, &reason)?))).await.map(drop);
    a.answer(&p, &On::Fleet, done).await
}

/// `POST /fleet/budget {usd | off}`: as `daffy fleet budget`.
async fn budget(State(a): State<Act>, p: Post) -> Response {
    let (usd, by) = (p.field("usd"), p.user.actor());
    let new = if usd.eq_ignore_ascii_case("off") { Ok(None) } else { Usd::parse(&usd).map(Some) };
    let done = match new {
        Err(e) => {
            Err(refused("invalid", e.to_string(), "Give dollars, for example 12.50, or off."))
        }
        Ok(new) => {
            a.write(move |db| Ok(Ok(calls::set_fleet_budget(db, &by, new)?))).await.map(drop)
        }
    };
    a.answer(&p, &On::Fleet, done).await
}

/// An agent's action that bulk can run too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Hold,
    Release,
    Pause,
    Resume,
    Compact,
}

impl Op {
    fn as_str(self) -> &'static str {
        match self {
            Self::Hold => "hold",
            Self::Release => "release",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Compact => "compact",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "hold" => Self::Hold,
            "release" => Self::Release,
            "pause" => Self::Pause,
            "resume" => Self::Resume,
            _ => return None,
        })
    }
}

fn agent_route(op: Op) -> MethodRouter<Act> {
    post(move |State(a): State<Act>, Path(agent): Path<String>, p: Post| async move {
        match a.agent(&agent).await {
            Ok(name) => {
                let done = run(&a, &name, op, &p).await;
                a.answer(&p, &On::Agent(name), done).await
            }
            Err(no) => a.answer(&p, &On::Fleet, Err(no)).await,
        }
    })
}

/// `op` on `agent`, in its own transaction.
async fn run(a: &Act, agent: &AgentName, op: Op, p: &Post) -> Result<(), No> {
    let (name, by, replica) = (agent.clone(), p.user.actor(), a.replica(agent));
    let reason = p.field("reason");
    let command = |op: OperatorOp| {
        let (name, by, reason) = (name.clone(), by.clone(), reason.clone());
        move |db: &mut FleetDb| {
            Ok(sup::command(db, &replica, &name, op, &by, &reason)
                .map(drop)
                .map_err(|e| sup_refusal(&e)))
        }
    };
    match op {
        Op::Pause => a.write(command(OperatorOp::Pause)).await,
        Op::Resume => a.write(command(OperatorOp::Resume)).await,
        Op::Compact => a.write(command(OperatorOp::Compact)).await,
        Op::Hold => {
            let reason = reason_or(p, "held from the dashboard");
            let done = move |db: &mut FleetDb| {
                Ok(sup::hold(db, &name, &by, &reason).map(drop).map_err(|e| def_refusal(&e)))
            };
            a.write(done).await
        }
        Op::Release => {
            let reason = reason_or(p, "released from the dashboard");
            let done = move |db: &mut FleetDb| {
                Ok(match sup::release(db, &name, &by, &reason) {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(ErrorBody::new(
                        "conflict",
                        format!("{name} is not held"),
                        Some("Only a held agent can be released.".into()),
                    )),
                    Err(e) => Err(def_refusal(&e)),
                })
            };
            a.write(done).await
        }
    }
}

/// A kill or start that failed on the agent VM, in the dashboard's words.
fn exec_refusal(mut e: ErrorBody, again: &str) -> No {
    if e.code == "exe_api_down" || e.code == "error" {
        e.hint = Some(format!("Check the daffy-exe-api integration on the fleet VM, then {again}"));
    }
    No::Refused(e)
}

/// `POST /agents/<a>/stop {reason}`: "Kill and start".
async fn stop(State(a): State<Act>, Path(agent): Path<String>, p: Post) -> Response {
    let name = match a.agent(&agent).await {
        Ok(name) => name,
        Err(no) => return a.answer(&p, &On::Fleet, Err(no)).await,
    };
    let reason = p.field("reason");
    let done = if reason.is_empty() {
        Err(refused("invalid", "a kill needs a reason", "Give a reason, then kill the agent."))
    } else {
        let killed = a.control.stop(&name, &p.user.actor(), &reason).await;
        killed.map(drop).map_err(|e| exec_refusal(e, "kill it again: its model calls are refused."))
    };
    a.answer(&p, &On::Agent(name), done).await
}

/// `POST /agents/<a>/start`: "Kill and start".
async fn start(State(a): State<Act>, Path(agent): Path<String>, p: Post) -> Response {
    let name = match a.agent(&agent).await {
        Ok(name) => name,
        Err(no) => return a.answer(&p, &On::Fleet, Err(no)).await,
    };
    let reason = reason_or(&p, "started from the dashboard");
    let done = match a.control.start(&name, &p.user.actor(), &reason).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(refused(
            "conflict",
            format!("{name} is not stopped"),
            "Start agent starts an agent that Kill agent stopped.",
        )),
        Err(e) => Err(exec_refusal(e, "start it again: it stays stopped.")),
    };
    a.answer(&p, &On::Agent(name), done).await
}

/// `POST /agents/<a>/poisoned/<step_id>/clear`: "Poisoned steps".
async fn clear(
    State(a): State<Act>,
    Path((agent, step)): Path<(String, String)>,
    p: Post,
) -> Response {
    let name = match a.agent(&agent).await {
        Ok(name) => name,
        Err(no) => return a.answer(&p, &On::Fleet, Err(no)).await,
    };
    let done = match step.parse::<u64>() {
        Err(_) => Err(refused("invalid", format!("{step} is no step id"), "Give a step's seq.")),
        Ok(step) => {
            let (n, by, replica) = (name.clone(), p.user.actor(), a.replica(&name));
            let clear = move |db: &mut FleetDb| {
                let done = sup::clear_poisoned(db, &replica, &n, Seq(step), &by);
                Ok(done.map(drop).map_err(|e| sup_refusal(&e)))
            };
            a.write(clear).await
        }
    };
    a.answer(&p, &On::Agent(name), done).await
}

/// `POST /alerts/ack {ids, note}`: `alert_acks` rows.
async fn ack(State(a): State<Act>, p: Post) -> Response {
    let ids = p.all("ids");
    let seqs: Result<Vec<Seq>, _> = ids.iter().map(|s| s.trim().parse().map(Seq)).collect();
    let done = match seqs {
        Ok(seqs) if !seqs.is_empty() => {
            let (by, note) = (p.user.actor(), p.field("note"));
            let ack = move |db: &mut FleetDb| {
                Ok(acks::ack(db, &seqs, &by, &note).map(drop).map_err(|e| sup_refusal(&e)))
            };
            a.write(ack).await
        }
        Ok(_) => Err(refused("invalid", "no alert selected", "Select the alerts to acknowledge.")),
        Err(_) => {
            Err(refused("invalid", "an alert id is not a number", "Select the alerts again."))
        }
    };
    a.answer(&p, &On::Alerts, done).await
}

/// `POST /fleet/bulk {op, agents}`: `op` on each agent, each in its own
/// transaction. All done: 303. Else 409 with each agent's result.
async fn bulk(State(a): State<Act>, p: Post) -> Response {
    let op = p.field("op");
    let agents = p.all("agents");
    let Some(op) = Op::parse(&op) else {
        let no = refused(
            "invalid",
            format!("no bulk action {op}"),
            "Pick pause, resume, hold or release.",
        );
        return a.answer(&p, &On::Fleet, Err(no)).await;
    };
    if agents.is_empty() {
        let no = refused("invalid", "no agent selected", "Select the agents first.");
        return a.answer(&p, &On::Fleet, Err(no)).await;
    }
    let mut results = Vec::new();
    for agent in &agents {
        let done = match a.agent(agent).await {
            Ok(name) => run(&a, &name, op, &p).await,
            Err(no) => Err(no),
        };
        results.push((agent, done));
    }
    if results.iter().all(|(_, r)| r.is_ok()) {
        return a.answer(&p, &On::Fleet, Ok(())).await;
    }
    let mut lines = Vec::new();
    for (agent, done) in &results {
        let result = match done {
            Ok(()) => "done".to_owned(),
            Err(No::Unknown) => "there is no such agent".to_owned(),
            Err(No::Refused(e) | No::Failed(e)) => {
                let hint = e.hint.as_deref().map(|h| format!(" {h}")).unwrap_or_default();
                format!("{} ({}).{hint}", e.error, e.code)
            }
        };
        lines.push(format!("{agent}: {result}"));
    }
    let failed = results.iter().filter(|(_, r)| r.is_err()).count();
    let head = format!("{failed} of {} agents refused {}.", results.len(), op.as_str());
    let boxes = alert_box(&Line::new().lead(&head).list(Some("bulk-results"), lines));
    let back = p.back(On::Fleet.page());
    a.refused(&p, &On::Fleet, &back, &boxes).await
}
