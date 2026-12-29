//! The model proxy (`fleetd/model-proxy.md`): `POST /v1/messages`, the
//! only path from an agent to a model. The checks, the rows and the
//! budgets are `daffy_core::proxy`; this module is their IO.
//!
//! - Check 1: the caller is in `agents` ([`definitions::unknown`], 404),
//!   and its `x-daffy-agent` is that agent or a descendant
//!   ([`attribution::path`], 403 `wrong_agent`, no row). The checks after
//!   it and the row use that path.
//! - Checks 2-3: [`proxy::gate`], the kill switch and holds of the path
//!   and its ancestors.
//! - Check 4: wait until the agent's replica has `x-daffy-step`, for at
//!   most `replica_wait` (503 with no `x-daffy-upstream`), then
//!   [`proxy::admit`] runs checks 4-6 and writes the row of a call that
//!   passes in the same transaction, so a call in flight counts against
//!   the budgets of the next ones (daffy-088544). An open step with no
//!   `step_started` for `x-daffy-attempt` yet ([`Stop::Pending`], a rerun
//!   not yet replicated) waits in the same `replica_wait`, then 503; that
//!   attempt with another hash is `not_logged`. Without the header (an
//!   older agentd), any other hash on the open step waits.
//! - [`forward`]: the original body bytes to `upstream`, the response
//!   streamed back as it comes.
//!
//! Every request past check 1 gets one `model_calls` row. The op
//! `fleet_budget` sets the fleet budget; a task resumes the paths (the agent
//! or a subagent, daffy-8771) whose budget
//! wait (`limits.budget_resume = "auto"`) has room, unless the path or an
//! ancestor is paused (daffy-15f2b1).

mod forward;

use forward::Row;

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::post;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::procedures::budget;
use daffy_core::fleet::{Actor, FleetError};
use daffy_core::proxy::calls::{self, Call};
use daffy_core::proxy::provider_down;
use daffy_core::proxy::{self, ATTEMPT, Body, Refusal, STEP, Stop};
use daffy_core::units::Usd;
use daffy_core::{Hash, Seq, replica};
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::features::proc_runner;
use crate::fleet::error_body;
use crate::http::{Vm, error};
use crate::{Feature, Fleet, Parts, attribution, blocking};

pub const FEATURE: Feature = Feature { schema: proxy::SCHEMA, recover: calls::recover, mount };

/// The largest request body: the API's 32 MB. axum's default (2 MB) is less
/// than one image of a `read` as base64 (`core/tools.md`, "`read` of an
/// image"), and a 413 pauses the agent.
const MAX_REQUEST: usize = 32 * 1024 * 1024;

/// How often check 4 looks at the replica while it waits.
const POLL: Duration = Duration::from_millis(20);
/// How often the budget task looks for room.
const BUDGET_TICK: Duration = Duration::from_millis(500);
/// How often the outage task looks for an outage old enough to alert.
const OUTAGE_TICK: Duration = Duration::from_millis(500);

#[derive(Clone)]
struct Proxy {
    fleet: Fleet,
    http: reqwest::Client,
}

fn mount(fleet: &Fleet) -> Parts {
    // No total timeout: agentd's `provider.total_timeout` bounds the call.
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default();
    let p = Proxy { fleet: fleet.clone(), http };
    let routes = Router::new()
        .route("/messages", post(messages))
        .layer(DefaultBodyLimit::max(MAX_REQUEST))
        .with_state(p);
    let op_fleet = fleet.clone();
    let task_fleet = fleet.clone();
    let outage_fleet = fleet.clone();
    Parts::new()
        .agent(routes)
        .op("fleet_budget", move |v| {
            let fleet = op_fleet.clone();
            async move { blocking(move || fleet_budget(&fleet, v)).await }
        })
        .task(budget_task(task_fleet))
        .task(outage_task(outage_fleet))
}

async fn messages(State(p): State<Proxy>, vm: Vm, headers: HeaderMap, body: Bytes) -> Response {
    let who = match attribution::who(&p.fleet, &vm, &headers, false).await {
        Ok(who) => who,
        Err(refused) => return *refused,
    };
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let step = header(STEP).and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let attempt: Option<u32> = header(ATTEMPT).and_then(|s| s.trim().parse().ok());
    let parsed = Body::parse(&body);
    let call = Call {
        path: who.path(),
        run: who.run().map(|r| r.path.run()),
        step_id: step,
        started_at: p.fleet.clock().now(),
        model: parsed.model.unwrap_or_default(),
        pinned: parsed.provider.and_then(|p| p.order).and_then(|o| o.into_iter().next()),
        request_hash: Hash::of(&body),
        bytes: body.len() as u64,
    };
    match checks(&p.fleet, &call, attempt, body.clone()).await {
        Ok(row) => forward::forward(&p, row, &headers, body).await,
        Err(Stop::Refused(r)) => {
            record(&p.fleet, &call, StatusCode::FORBIDDEN, Some(r.clone())).await;
            // K11: the run has ended before agentd reads the refusal.
            if let Some(run) = call.run.filter(|_| budget::ends_run(r.code)) {
                proc_runner::budget::fail(&p.fleet, run, r.message.clone()).await;
            }
            attribution::refused(&r)
        }
        Err(Stop::Failed(why) | Stop::Pending(why)) => {
            record(&p.fleet, &call, StatusCode::SERVICE_UNAVAILABLE, None).await;
            unavailable(why)
        }
    }
}

/// fleetd cannot check the call now: 503 with no `x-daffy-upstream`, which
/// agentd retries as unreachable.
fn unavailable(why: String) -> Response {
    let hint = "agentd retries; if it lasts, check the agent's replication (daffy fleet status)";
    error(StatusCode::SERVICE_UNAVAILABLE, &ErrorBody::new("unavailable", why, Some(hint.into())))
}

/// The row of a call that did not go upstream. A failure to write it is
/// lost with the answer: the call did not happen.
async fn record(fleet: &Fleet, call: &Call, status: StatusCode, r: Option<Refusal>) {
    let (fleet, call) = (fleet.clone(), call.clone());
    let _ = blocking(move || {
        fleet
            .write(|db| calls::refused(db, &call, status.as_u16(), r.as_ref()))
            .map_err(|e| error_body(&e))
    })
    .await;
}

fn failed(e: &ErrorBody) -> Stop {
    Stop::Failed(e.error.clone())
}

/// Checks 2-6 of the caller's path, with the replica wait of check 4.
async fn checks(
    fleet: &Fleet,
    call: &Call,
    attempt: Option<u32>,
    body: Bytes,
) -> Result<Row, Stop> {
    let agent = call.path.clone();
    let (f, a, run) = (fleet.clone(), agent.clone(), call.run.is_some());
    blocking(move || {
        let db = f.reader().map_err(|e| error_body(&e))?;
        // A run is cancelled, not held: no hold applies to its paths.
        Ok(if run { proxy::kill_switch(db.db()) } else { proxy::gate(db.db(), &a) })
    })
    .await
    .map_err(|e| failed(&e))??;
    let path = replica::file(fleet.data(), &agent);
    let step = Seq(call.step_id);
    let deadline = Instant::now() + fleet.settings().replica_wait;
    loop {
        let p = path.clone();
        let at = blocking(move || Ok(open(&p).and_then(|r| proxy::replicated(&r))))
            .await
            .map_err(|e| failed(&e))?;
        if matches!(at, Ok(seq) if seq >= step) {
            break;
        }
        if Instant::now() >= deadline {
            return Err(Stop::Failed(format!(
                "agent {agent}'s replica does not have step {step} after proxy.replica_wait"
            )));
        }
        tokio::time::sleep(POLL).await;
    }
    // A rerun's other bytes: wait for its `step_started` too, then 503.
    loop {
        match admit(fleet.clone(), path.clone(), call.clone(), attempt, body.clone()).await {
            Err(Stop::Pending(_)) if Instant::now() < deadline => {
                tokio::time::sleep(POLL).await;
            }
            Err(Stop::Pending(why)) => return Err(Stop::Failed(why)),
            other => return other,
        }
    }
}

/// Checks 4-6 of `c` and its row, in one write ([`proxy::admit`]). The
/// row's guard comes out of the blocking task: if agentd went away, it is
/// dropped there and finishes the row.
async fn admit(
    fleet: Fleet,
    path: PathBuf,
    call: Call,
    attempt: Option<u32>,
    body: Bytes,
) -> Result<Row, Stop> {
    blocking(move || {
        let replica = match open(&path) {
            Ok(r) => r,
            Err(stop) => return Ok(Err(stop)),
        };
        let admitted = fleet.write(|db| proxy::admit(db, &replica, &call, attempt, &body));
        let row = |id| Row::new(fleet.clone(), id, call.run);
        admitted.map(|a| a.map(row)).map_err(|e| error_body(&e))
    })
    .await
    .map_err(|e| failed(&e))?
}

/// The replica at `path`, read-only: its writer is the replication feature.
fn open(path: &Path) -> Result<Connection, Stop> {
    if !path.exists() {
        return Err(Stop::Failed("the agent has no replica yet".into()));
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Ok(Connection::open_with_flags(path, flags)?)
}

#[derive(Deserialize)]
struct BudgetArgs {
    /// USD as `"12.50"`; `null` turns the budget off.
    usd: Option<String>,
}

/// Op `fleet_budget` (`daffy fleet budget <usd>` / `--off`): `{old, new}`.
fn fleet_budget(fleet: &Fleet, v: Value) -> Result<Value, ErrorBody> {
    let hint = || Some("give usd as dollars, for example \"12.50\", or null for off".into());
    let args: BudgetArgs = serde_json::from_value(v)
        .map_err(|e| ErrorBody::new("invalid", format!("bad request: {e}"), hint()))?;
    let usd = match args.usd.as_deref().map(Usd::parse) {
        None => None,
        Some(Ok(u)) => Some(u),
        Some(Err(e)) => return Err(ErrorBody::new("invalid", e.to_string(), hint())),
    };
    let set = fleet
        .write(|db| calls::set_fleet_budget(db, &Actor::Operator, usd))
        .map_err(|e| error_body(&e))?;
    Ok(json!({ "old": set.old, "new": set.new }))
}

/// Resumes agents whose budget wait has room, until fleetd stops.
async fn budget_task(fleet: Fleet) {
    loop {
        tokio::time::sleep(BUDGET_TICK).await;
        let f = fleet.clone();
        let _ = blocking(move || {
            let now = f.clock().now();
            let data = f.data().to_path_buf();
            f.write(|db| calls::resume_due(db, now, &data)).map_err(|e: FleetError| error_body(&e))
        })
        .await;
    }
}

/// Raises the fleet's `provider_down` alert of each upstream outage that is
/// `supervision.provider_down_after` old, until fleetd stops (O26).
async fn outage_task(fleet: Fleet) {
    loop {
        tokio::time::sleep(OUTAGE_TICK).await;
        let f = fleet.clone();
        let after = fleet.settings().provider_down_after;
        let _ = blocking(move || {
            let now = f.clock().now();
            f.write(|db| provider_down::sweep(db, now, after))
                .map(drop)
                .map_err(|e: FleetError| error_body(&e))
        })
        .await;
    }
}

#[cfg(test)]
mod tests;
