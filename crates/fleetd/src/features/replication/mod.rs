//! The replication feature (`agentd/replication.md`): one replica file per
//! agent under `<data>/replicas/`, the agent routes that write and serve
//! it, the operator's `restore` and `replica_rebuild`, and the watch
//! (`replication_lag`, `replica_corrupt`) over every replica, an agent's or
//! a child's.
//!
//! - `POST /v1/replica`: a push, through [`Replica::accept`].
//! - `GET /v1/replica/state`: `{epoch, replicated_seq, last_hash}`.
//! - `GET /v1/replica/restore`: the restore file, once `restore` ran.
//!
//! A caller that is not in the definitions feature's `agents` gets 404
//! `not_found` ([`definitions::unknown`]); each agent has a replica of its
//! own name, made by its first push that fleetd does not refuse. A
//! procedure run's VM (caller `Run`) pushes each agent call's log as
//! `run-<id>/c<n>-<k>` (`run-<id>/e<epoch>-c<n>-<k>` from epoch 2), a child
//! of `run-<id>` (`replicas/run-<id>/c<n>-<k>.db`). From M7
//! each child has one too, at its `x-daffy-agent` path
//! (`replicas/<agent>/<name>.db`, `replicas/<agent>/sub-<step_id>.db`,
//! `replicas/<agent>/<name>/sub-<step_id>.db`, A6). A push, state or
//! restore request whose `x-daffy-agent` is no path of the VM's agent gets 409
//! `wrong_agent` ([`log_of`]).

mod ops;

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Json, State as Extract};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::supervision;
use daffy_core::log::{LogError, Row};
use daffy_core::procedure::attribution::{self as run_attribution, RunRefused};
use daffy_core::replica::{self, AcceptError, Accepted, Push, Reject, Replica, State};
use daffy_core::{Clock, Seq, Timestamp};

use super::definitions;
use crate::fleet::error_body;
use crate::http::{Vm, error};
use crate::{Feature, Fleet, Parts, attribution, blocking, no_recover};

pub const FEATURE: Feature = Feature { schema: replica::SCHEMA, recover: no_recover, mount };

/// The open replicas. Each has one writer: its own mutex, held for one
/// request on a blocking thread.
#[derive(Clone)]
pub(crate) struct Replicas {
    fleet: Fleet,
    data: PathBuf,
    dir: PathBuf,
    clock: Arc<dyn Clock>,
    open: Arc<Mutex<HashMap<String, Arc<Mutex<Replica>>>>>,
    /// Each agent's accepted pushes since fleetd started ([`RACE_GRACE`]).
    accepted: Arc<Mutex<HashMap<String, u64>>>,
}

/// How long a `diverged` to a resend waits for an accepted push before it
/// is supervision's `rejected`: agentd goes on from fleetd's row when the
/// resend raced a purge ([`replica::resume`]), and sends at once.
const RACE_GRACE: Duration = Duration::from_secs(2);

pub(crate) fn hold<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Replicas {
    fn new(fleet: &Fleet) -> Self {
        Self {
            fleet: fleet.clone(),
            data: fleet.data().to_owned(),
            dir: fleet.data().join(replica::DIR),
            clock: fleet.clock().clone(),
            open: Arc::default(),
            accepted: Arc::default(),
        }
    }

    fn path(&self, agent: &str) -> PathBuf {
        replica::file(&self.data, agent)
    }

    /// `agent`'s replica, if it has one.
    fn find(&self, agent: &str) -> Result<Option<Arc<Mutex<Replica>>>, LogError> {
        let mut open = hold(&self.open);
        self.found(&mut open, agent)
    }

    /// `agent`'s replica; a new one that accepts `epoch` when it has none.
    fn find_or_create(&self, agent: &str, epoch: u64) -> Result<Arc<Mutex<Replica>>, LogError> {
        let mut open = hold(&self.open);
        if let Some(r) = self.found(&mut open, agent)? {
            return Ok(r);
        }
        let path = self.path(agent);
        // A child's file is under its parent's name: each directory on the
        // way is fleetd's alone, as `replicas/` is.
        let mut dir = path.parent().map(PathBuf::from);
        while let Some(d) = dir.filter(|d| d.starts_with(&self.dir)) {
            fs::create_dir_all(&d)?;
            fs::set_permissions(&d, fs::Permissions::from_mode(0o700))?;
            dir = d.parent().map(PathBuf::from);
        }
        let replica = Replica::create(&path, epoch, self.clock.clone())?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let replica = Arc::new(Mutex::new(replica));
        open.insert(agent.to_owned(), replica.clone());
        Ok(replica)
    }

    fn found(
        &self,
        open: &mut HashMap<String, Arc<Mutex<Replica>>>,
        agent: &str,
    ) -> Result<Option<Arc<Mutex<Replica>>>, LogError> {
        if let Some(r) = open.get(agent) {
            return Ok(Some(r.clone()));
        }
        let path = self.path(agent);
        // Only a file that is not there is no replica: any other stat
        // failure is an error, never a new replica over the old one.
        match fs::metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        let replica = Arc::new(Mutex::new(Replica::open(&path, self.clock.clone())?));
        open.insert(agent.to_owned(), replica.clone());
        Ok(Some(replica))
    }

    /// Forgets `agent`'s open replica (before its file is replaced).
    fn close(&self, agent: &str) {
        hold(&self.open).remove(agent);
    }

    /// How many pushes of `agent` fleetd accepted since it started.
    fn accepts(&self, agent: &str) -> u64 {
        hold(&self.accepted).get(agent).copied().unwrap_or(0)
    }

    /// The paths that have a replica file, at every depth: an agent's
    /// `pm`, a child's `pm/lead` or `pm/lead/sub-3` (M7, A6).
    fn agents(&self) -> Vec<String> {
        let mut out = Vec::new();
        walk(&self.dir, "", 0, &mut out);
        out.sort();
        out
    }
}

/// How many directories deep a replica path goes: `<agent>/<name>/` is the
/// deepest (A3), so `replicas/pm/lead/sub-3.db`.
const DEPTH: usize = 2;

/// Adds to `out` the path of each replica file under `dir`, `prefix` the
/// path of `dir` from `replicas/` and `depth` its segments.
fn walk(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.filter_map(Result::ok) {
        let Ok(name) = entry.file_name().into_string() else { continue };
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        if is_dir && depth < DEPTH {
            walk(&entry.path(), &path_of(prefix, &name), depth + 1, out);
        } else if !is_dir && let Some(stem) = name.strip_suffix(".db") {
            out.push(path_of(prefix, stem));
        }
    }
}

/// `stem` under `prefix`: a replica's path, an agent's or a child's.
fn path_of(prefix: &str, stem: &str) -> String {
    if prefix.is_empty() { stem.to_owned() } else { format!("{prefix}/{stem}") }
}

/// The largest push body. A push holds at least one row, and a row's blob
/// can be an image of a `read` (up to 3.75 MiB, 5 MiB as base64): more than
/// axum's default of 2 MB.
const MAX_PUSH: usize = 16 * 1024 * 1024;

fn mount(fleet: &Fleet) -> Parts {
    let replicas = Replicas::new(fleet);
    let routes = Router::new()
        .route("/replica", post(push))
        .route("/replica/state", get(state))
        .route("/replica/restore", get(restore_file))
        .layer(DefaultBodyLimit::max(MAX_PUSH))
        .with_state(replicas.clone());
    ops::parts(Parts::new().agent(routes), fleet, &replicas)
}

/// Runs `f` on a blocking thread; a panic is a 500.
async fn off<F: FnOnce() -> Response + Send + 'static>(f: F) -> Response {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| internal(&e))
}

fn internal(e: &tokio::task::JoinError) -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        &ErrorBody::new("internal", format!("the request failed: {e}"), None),
    )
}

pub(crate) fn log_error(e: &LogError) -> Response {
    let status = match e {
        LogError::DiskFull { .. } => StatusCode::INSUFFICIENT_STORAGE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    error(status, &ErrorBody::new(e.code(), e.to_string(), e.hint().map(str::to_owned)))
}

/// Check 1 of a push, a state or a restore request (`agentd/replication.md`,
/// "Push"): the log that the request's `x-daffy-agent` names. An agent's
/// VM: it is in `agents` (404) and names itself or a descendant. A run's
/// VM: its live pass names an agent call's log of its current epoch
/// (`run-<id>/c<n>-<k>`, `run-<id>/e<epoch>-c<n>-<k>` from epoch 2)
/// ([`attribution::check_log`]: 409 `stale_pass`), `fleetd/procedures.md`,
/// "Data". Any other value is 409 `wrong_agent`.
async fn log_of(fleet: &Fleet, vm: &Vm, headers: &HeaderMap) -> Result<String, Box<Response>> {
    let wrong = |text| {
        Box::new((StatusCode::CONFLICT, Json(replica::Refusal::wrong_agent(text))).into_response())
    };
    let run = match vm {
        Vm::Agent(name) => {
            if let Some(refused) = definitions::unknown(fleet, name).await {
                return Err(Box::new(refused));
            }
            return attribution::path(name, headers).map(|p| p.to_string()).map_err(wrong);
        }
        Vm::Run(run) => *run,
    };
    let raw = match attribution::header(headers) {
        Ok(raw) => raw.map(str::to_owned),
        Err(text) => return Err(wrong(text)),
    };
    let f = fleet.clone();
    let checked = blocking(move || {
        let db = f.reader().map_err(|e| error_body(&e))?;
        run_attribution::check_log(db.db(), run.run, run.pass, raw.as_deref())
            .map_err(|e| error_body(&e))
    })
    .await;
    match checked {
        Ok(Ok(caller)) => Ok(caller.path.to_string()),
        Ok(Err(RunRefused::Refused(r))) => Err(wrong(r.message)),
        Ok(Err(RunRefused::Stale(text))) => Err(Box::new(attribution::stale(text))),
        Err(e) => Err(Box::new(error(StatusCode::SERVICE_UNAVAILABLE, &e))),
    }
}

async fn push(
    Extract(replicas): Extract<Replicas>,
    vm: Vm,
    headers: HeaderMap,
    Json(push): Json<Push>,
) -> Response {
    let log = match log_of(&replicas.fleet, &vm, &headers).await {
        Ok(log) => log,
        Err(refused) => return *refused,
    };
    let r = replicas.clone();
    let done = tokio::task::spawn_blocking(move || answer(&r, &log, &push)).await;
    let (response, raced) = done.unwrap_or_else(|e| (internal(&e), None));
    if let Some((agent, seen, at)) = raced {
        tokio::spawn(async move {
            tokio::time::sleep(RACE_GRACE).await;
            let _ = tokio::task::spawn_blocking(move || {
                if replicas.accepts(&agent) == seen {
                    let code = Reject::Diverged.code();
                    let _ = replicas.fleet.write(|db| supervision::rejected(db, &agent, code, at));
                }
            })
            .await;
        });
    }
    response
}

/// A diverged resend that waits for [`RACE_GRACE`]: the agent, its
/// accepted pushes then, and the refusal's time.
type Raced = (String, u64, Timestamp);

/// The answer to `agent`'s `push`, and supervision's `rejected` status: a
/// refusal other than `behind`, at once, except a `diverged` to a resend.
fn answer(replicas: &Replicas, agent: &str, push: &Push) -> (Response, Option<Raced>) {
    let answer = accept(replicas, agent, push);
    let mut raced = None;
    let _ = match &answer {
        Ok(accepted) => {
            replicas.fleet.changes().committed(agent, accepted.replicated_seq);
            *hold(&replicas.accepted).entry(agent.to_owned()).or_default() += 1;
            replicas.fleet.write(|db| supervision::accepted(db, agent))
        }
        Err(AcceptError::Refused(r))
            if r.error == Reject::Diverged && push.after.seq < r.replicated_seq =>
        {
            raced = Some((agent.to_owned(), replicas.accepts(agent), replicas.clock.now()));
            Ok(())
        }
        Err(AcceptError::Refused(r)) if r.error != Reject::Behind => {
            let now = replicas.clock.now();
            replicas.fleet.write(|db| supervision::rejected(db, agent, r.error.code(), now))
        }
        Err(_) => Ok(()),
    };
    let response = match answer {
        Ok(accepted) => Json(accepted).into_response(),
        Err(AcceptError::Refused(r)) => (StatusCode::CONFLICT, Json(r)).into_response(),
        Err(AcceptError::Invalid(why)) => {
            let hint = Some("send contiguous events after `after`, with their blobs".into());
            error(StatusCode::BAD_REQUEST, &ErrorBody::new("invalid", why, hint))
        }
        Err(AcceptError::Log(e)) => {
            if replica::is_corrupt(&e) {
                // The watch opens it again and raises `replica_corrupt`.
                replicas.close(agent);
            }
            log_error(&e)
        }
    };
    (response, raced)
}

/// [`Replica::accept`] on `agent`'s replica. The first push that passes
/// [`Replica::check_new`] makes the file: a refused one leaves none.
fn accept(replicas: &Replicas, agent: &str, push: &Push) -> Result<Accepted, AcceptError> {
    let replica = if let Some(r) = replicas.find(agent)? {
        r
    } else {
        Replica::check_new(agent, push)?;
        replicas.find_or_create(agent, push.epoch)?
    };
    hold(&replica).accept(agent, push)
}

async fn state(Extract(replicas): Extract<Replicas>, vm: Vm, headers: HeaderMap) -> Response {
    let log = match log_of(&replicas.fleet, &vm, &headers).await {
        Ok(log) => log,
        Err(refused) => return *refused,
    };
    off(move || {
        let state = match replicas.find(&log) {
            Ok(None) => State { epoch: None, replicated_seq: Seq(0), last_hash: Row::none_hash() },
            Ok(Some(r)) => match hold(&r).row() {
                Ok(row) => row.state(),
                Err(e) => return log_error(&e),
            },
            Err(e) => return log_error(&e),
        };
        Json(state).into_response()
    })
    .await
}

/// Step 2 of a restore, from `daffy-restore` on the agent's VM: the log
/// that `x-daffy-agent` names (check 1, as a push), the VM's agent's
/// without it.
async fn restore_file(
    Extract(replicas): Extract<Replicas>,
    vm: Vm,
    headers: HeaderMap,
) -> Response {
    let log = match log_of(&replicas.fleet, &vm, &headers).await {
        Ok(log) => log,
        Err(refused) => return *refused,
    };
    off(move || {
        let agent = log.as_str();
        let no_restore = || {
            let hint = format!("run daffy restore {agent} on the fleet VM first");
            let body =
                ErrorBody::new("conflict", format!("no restore of {agent} is open"), Some(hint));
            error(StatusCode::CONFLICT, &body)
        };
        let replica = match replicas.find(agent) {
            Ok(Some(r)) => r,
            Ok(None) => return no_restore(),
            Err(e) => return log_error(&e),
        };
        let replica = hold(&replica);
        match replica.restore_pending() {
            Ok(true) => {}
            Ok(false) => return no_restore(),
            Err(e) => return log_error(&e),
        }
        let tmp = replicas.dir.join(format!("{agent}.restore-{}.db", replicas.clock.now()));
        let _ = fs::remove_file(&tmp);
        let bytes = replica.restore_file(&tmp).and_then(|()| Ok(fs::read(&tmp)?));
        let _ = fs::remove_file(&tmp);
        match bytes {
            Ok(b) => ([(header::CONTENT_TYPE, "application/vnd.sqlite3")], Bytes::from(b))
                .into_response(),
            Err(e) => log_error(&e),
        }
    })
    .await
}

#[cfg(test)]
mod child_tests;
#[cfg(test)]
mod tests;
