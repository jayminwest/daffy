//! The tool gateway (`fleetd/gateway.md`): `POST /v1/tools/call`, the only
//! path from an agent to an external tool, and `GET /v1/tools/search`. The
//! checks, the tables and the texts are `daffy_core::fleet::gateway` and
//! `daffy_core::codemode`; this module is their IO.
//!
//! - Check 1: the caller is in `agents` ([`definitions::unknown`], 404),
//!   and its `x-daffy-agent` is that agent or a descendant
//!   ([`attribution::path`], 403 `wrong_agent`). The checks after it, the
//!   key and the row use that path.
//! - Check 2: poll the agent's replica with [`gateway::logged`] until it
//!   has the call's `gateway_call_started`, for at most
//!   `proxy.replica_wait`; then [`Missing::stop`] (503 or `not_logged`).
//! - Checks 3-7: [`gateway::claim`], one transaction on the one writer, so
//!   two requests with one key never both reach the backend. A key in
//!   flight waits for its row, at most `gateway.call_timeout`.
//! - The send: a task of its own, so a request that goes away does not
//!   leave its row `sent`. [`backend::Backend`] is the seam to the
//!   backends; the answer is stored with [`gateway::finish`].
//! - Start step 3 ([`gateway::recover`]): every `sent` row is `unknown`;
//!   then the built-in backend `fleet` gets its row and catalog.
//! - [`fleet`]: the built-in backend `fleet`, which fleetd answers itself
//!   (`fleetd/fleet-tools.md`).
//! - [`mcp::Client`] is the backend a real fleetd sends to; [`backends`]
//!   adds and refreshes backends, and its task refreshes each one every
//!   `gateway.refresh_every`.
//! - [`admin`]: the operator's ops behind `daffy tools`.
//! - [`auth`]: a `github-app` backend's [`Endpoint`] carries the GitHub
//!   App's gateway token as its [`Bearer`] (`fleetd/github-app.md`).

pub mod admin;
pub mod auth;
pub mod backend;
pub mod backends;
mod fleet;
pub mod mcp;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use daffy_core::codemode::CallError;
use daffy_core::codemode::gateway::{Answer, CALL, Call, STEP, Search};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::gateway::{
    self, Claim, Claimed, Logged, Missing, Reply, RunClaim, Target, answer_of,
};
use daffy_core::fleet::gateway::{builtin, catalog};
use daffy_core::fleet::{FleetDb, FleetError};
use daffy_core::procedure::attribution::{RunCaller, RunPath};
use daffy_core::proxy::{Code, Refusal, Stop};
use daffy_core::step::IdemKey;
use daffy_core::{Seq, replica};
use rusqlite::{Connection, OpenFlags};
use tokio::time::Instant;

pub use auth::{Credential, use_credential};
pub use backend::{
    AGENT, Backend, Bearer, Endpoint, IDEMPOTENCY_KEY, Origin, backend, use_backend,
};
pub use backends::refresh;

use crate::attribution::{self, refused};
use crate::fleet::error_body;
use crate::http::{Vm, error};
use crate::{Feature, Fleet, Parts, blocking};

pub const FEATURE: Feature = Feature { schema: gateway::SCHEMA, recover, mount };

/// Start step 3: every `sent` row is `unknown`, and the built-in backend
/// `fleet` has its row and this binary's catalog (`fleetd/fleet-tools.md`,
/// "Backend row and catalog").
fn recover(db: &mut FleetDb) -> Result<(), FleetError> {
    gateway::recover(db)?;
    builtin::ensure(db).map(|_| ())
}

/// How often check 2 and a wait for a key in flight look again.
const POLL: Duration = Duration::from_millis(20);

fn mount(fleet: &Fleet) -> Parts {
    use_backend(fleet, Arc::new(mcp::Client::new(fleet.settings().call_timeout)));
    let routes = Router::new()
        .route("/tools/call", post(call))
        .route("/tools/search", get(search))
        .with_state(fleet.clone());
    admin::parts(Parts::new().agent(routes).task(backends::run(fleet.clone())), fleet)
}

fn invalid(message: String, hint: &str) -> Response {
    error(StatusCode::BAD_REQUEST, &ErrorBody::new("invalid", message, Some(hint.into())))
}

/// fleetd cannot check or record the call now: 503, which agentd retries
/// as unreachable.
fn unavailable(why: String) -> Response {
    let hint = "agentd retries; if it lasts, check the agent's replication (daffy fleet status)";
    error(StatusCode::SERVICE_UNAVAILABLE, &ErrorBody::new("unavailable", why, Some(hint.into())))
}

fn stopped(stop: Stop) -> Response {
    match stop {
        Stop::Refused(r) => refused(&r),
        Stop::Failed(why) | Stop::Pending(why) => unavailable(why),
    }
}

async fn call(State(fleet): State<Fleet>, vm: Vm, headers: HeaderMap, body: Bytes) -> Response {
    let who = match attribution::who(&fleet, &vm, &headers, true).await {
        Ok(who) => who,
        Err(refused) => return *refused,
    };
    let agent = who.path();
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let (Some(step), Some(n)) = (
        header(STEP).and_then(|s| s.trim().parse::<u64>().ok()),
        header(CALL).and_then(|s| s.trim().parse::<u32>().ok()),
    ) else {
        return invalid(
            format!("a tool call needs the headers {STEP} and {CALL}"),
            "agentd sends both; update agentd",
        );
    };
    let call: Call = match serde_json::from_slice(&body) {
        Ok(c) => c,
        Err(e) => {
            return invalid(format!("bad tool call body: {e}"), "send {\"tool\":…,\"args\":…}");
        }
    };
    let checked = match who.run() {
        Some(r) if r.path == RunPath::Script(r.path.run()) => {
            execute_logged(&fleet, r, Seq(step), n, &call).await
        }
        _ => logged(&fleet, &agent, Seq(step), n, &call).await,
    };
    let epoch = match checked {
        Ok(epoch) => epoch,
        Err(no) => return stopped(no),
    };
    let key = IdemKey::step(agent.as_str(), epoch, Seq(step)).call(n);
    let run = who.run().map(|r| r.procedure.clone());
    let one = Owned { key, agent, step: Seq(step), n, call, run };
    let (f, c) = (fleet.clone(), one.clone());
    let claimed = blocking(move || {
        f.write(|db| db.transaction(|tx| gateway::claim(tx, &c.claim())))
            .map_err(|e| error_body(&e))
    })
    .await;
    let answer = match claimed {
        Err(e) => return unavailable(e.error),
        Ok(Claimed::Refused(r)) => return refused(&r),
        Ok(Claimed::Answered(a)) => a,
        Ok(Claimed::InFlight) => wait(&fleet, &one).await,
        Ok(Claimed::Send(to)) => {
            // The send and its row finish even if agentd goes away.
            match tokio::spawn(send(fleet.clone(), one, to)).await {
                Ok(Ok(a)) => a,
                Ok(Err(e)) => return unavailable(e.error),
                Err(e) => return unavailable(format!("the tool call failed: {e}")),
            }
        }
    };
    Json(answer).into_response()
}

/// One call's [`Claim`] with owned fields, to move into blocking work.
#[derive(Clone)]
struct Owned {
    key: String,
    agent: String,
    step: Seq,
    n: u32,
    call: Call,
    /// A run's call: its procedure.
    run: Option<String>,
}

impl Owned {
    fn claim(&self) -> Claim<'_> {
        Claim {
            key: &self.key,
            agent: &self.agent,
            step_id: self.step,
            n: self.n,
            call: &self.call,
            run: self.run.as_deref().map(|procedure| RunClaim { procedure }),
        }
    }
}

/// Check 2 on the replica of `agent`, a caller's path, polled until
/// `proxy.replica_wait`: the replica's epoch.
async fn logged(fleet: &Fleet, agent: &str, step: Seq, n: u32, call: &Call) -> Result<u64, Stop> {
    let path = replica::file(fleet.data(), agent);
    let deadline = Instant::now() + fleet.settings().replica_wait;
    loop {
        let (p, a, c) = (path.clone(), agent.to_owned(), call.clone());
        let checked =
            blocking(move || Ok(open(&p).and_then(|r| gateway::logged(&r, &a, step, n, &c))))
                .await
                .map_err(|e| Stop::Failed(e.error))?;
        match checked? {
            Logged::Yes { epoch } => return Ok(epoch),
            Logged::NotYet(missing) if Instant::now() >= deadline => return Err(missing.stop()),
            Logged::NotYet(_) => tokio::time::sleep(POLL).await,
        }
    }
}

/// Check 2 of a run's script (`run-<id>`): its `execute` of call `n` is
/// `Started` in the journal with the body's tool and args, at step 0
/// (`fleetd/procedures.md`, "Model proxy and gateway"). No wait: fleetd
/// committed the entry before the runner sent it. The run's epoch, for the
/// key `run-<id>/<epoch>/0/<n>`.
async fn execute_logged(
    fleet: &Fleet,
    run: &RunCaller,
    step: Seq,
    n: u32,
    call: &Call,
) -> Result<u64, Stop> {
    let (f, id, epoch, c) = (fleet.clone(), run.path.run(), run.epoch, call.clone());
    let missing = blocking(move || {
        let db = f.reader().map_err(|e| error_body(&e))?;
        daffy_core::procedure::attribution::execute_logged(db.db(), id, epoch, n, &c.tool, &c.args)
            .map_err(|e| error_body(&e))
    })
    .await
    .map_err(|e| Stop::Failed(e.error))?;
    let text = if step == Seq(0) {
        missing
    } else {
        Some(format!("a script's execute is step 0, not {step}. Report this as a bug"))
    };
    match text {
        None => Ok(u64::from(epoch)),
        Some(text) => Err(Stop::Refused(Refusal::new(Code::NotLogged, text))),
    }
}

/// The replica at `path`, read-only: its writer is the replication feature.
fn open(path: &Path) -> Result<Connection, Stop> {
    if !path.exists() {
        let text = "the agent has no replica yet".to_owned();
        return Err(Missing { behind: true, text }.stop());
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Ok(Connection::open_with_flags(path, flags)?)
}

/// A key in flight: its answer once stored, for at most
/// `gateway.call_timeout`, else `unknown`.
async fn wait(fleet: &Fleet, one: &Owned) -> Answer {
    let deadline = Instant::now() + fleet.settings().call_timeout;
    loop {
        let (f, key) = (fleet.clone(), one.key.clone());
        let stored = blocking(move || {
            let db = f.reader().map_err(|e| error_body(&e))?;
            answer_of(db.db(), &key).map_err(|e| error_body(&e))
        })
        .await;
        if let Ok(Some(answer)) = stored {
            return answer;
        }
        if Instant::now() >= deadline {
            return Answer::failed(&CallError::Unknown { n: one.n, tool: one.call.tool.clone() });
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Sends a claimed call to its backend and stores the answer. A call of
/// the built-in backend `fleet` is answered by [`fleet::call`]. A
/// `github-app` backend's call first takes the gateway's token; with none
/// (no App, a failed mint), or a URL that fails [`auth::refusal`], nothing
/// is sent: `backend_failed`.
async fn send(fleet: Fleet, one: Owned, to: Target) -> Result<Answer, ErrorBody> {
    let started = Instant::now();
    let origin = Origin { agent: one.agent.clone(), key: one.key.clone() };
    let timeout = fleet.settings().call_timeout;
    let reply = if to.url == builtin::URL {
        let answering = fleet::call(&fleet, &one.agent, &to.name, &one.call.args);
        tokio::time::timeout(timeout, answering).await.unwrap_or(Reply::Unknown)
    } else {
        match auth::endpoint(&fleet, &to.url, to.auth).await {
            Ok(at) => {
                let sending =
                    backend(&fleet).call(at, to.name.clone(), one.call.args.clone(), origin);
                tokio::time::timeout(timeout, sending).await.unwrap_or(Reply::Unknown)
            }
            Err(why) => Reply::NotSent(why),
        }
    };
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let max = fleet.settings().max_result.0;
    blocking(move || {
        fleet
            .write(|db| gateway::finish(db.db(), &one.claim(), &to, reply, ms, max))
            .map_err(|e| error_body(&e))
    })
    .await
}

async fn search(
    State(fleet): State<Fleet>,
    vm: Vm,
    headers: HeaderMap,
    query: Result<Query<Search>, QueryRejection>,
) -> Response {
    let who = match attribution::who(&fleet, &vm, &headers, true).await {
        Ok(who) => who,
        Err(refused) => return *refused,
    };
    let (agent, procedure) = (who.path(), who.run().map(|r| r.procedure.clone()));
    let Query(q) = match query {
        Ok(q) => q,
        Err(e) => return invalid(e.body_text(), "send ?q=<query>&limit=<n>"),
    };
    let found = blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        catalog::search(db.db(), &agent, procedure.as_deref(), &q).map_err(|e| error_body(&e))
    })
    .await;
    match found {
        Ok(found) => Json(found).into_response(),
        Err(e) => unavailable(e.error),
    }
}
