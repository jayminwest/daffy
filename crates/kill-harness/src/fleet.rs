//! The fake fleetd of a run with replication on: the replica routes of
//! fleetd's `replication` feature (`agentd/replication.md`, "Push") on
//! [`Replica`], the core that fleetd uses, one replica per log that
//! `x-daffy-agent` names (the agent's, and each child's: `core/children.md`,
//! "Attribution"), the save of a subagent's definition, and the gateway's
//! call route ([`Gateway`]), over plain HTTP/1.1 on a loopback port. It lives in the
//! harness, so it outlives each kill of agentd and the replica grows across
//! restarts. Every other route answers 503: agentd's definition sync and
//! command tasks retry and append no event.
//!
//! One thread accepts; one thread serves each connection, one request,
//! then `Connection: close`. A kill of agentd mid-request only breaks a
//! connection: [`Replica::accept`] writes in one transaction or not at all.

use std::collections::BTreeMap;
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context as _, Result};
use daffy_core::Seq;
use daffy_core::codemode::gateway::CALL_PATH;
use daffy_core::log::Row;
use daffy_core::proxy::AGENT;
use daffy_core::replica::{AcceptError, Push, Replica, ReplicaRow, State};

use crate::gateway::Gateway;
use crate::http::{self, Request};

/// The `X-Exedev-Source-Vm` of every request: the agent's name in
/// [`crate::script::DEFINITION`].
pub const CALLER: &str = "kill";

/// The replica, made by the first push that passes [`Replica::check_new`].
pub type Shared = Arc<Mutex<Option<Replica>>>;

/// The replica of each child's log, by its path (`kill/sub-<step_id>`,
/// `kill/<name>`).
pub type Children = Arc<Mutex<BTreeMap<String, Replica>>>;

/// Locks `m`; a panic in a handler leaves the replica as SQLite left it.
pub fn hold<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Fleet {
    /// `http://127.0.0.1:<port>`, for agentd's `--fleetd`.
    pub url: String,
    pub replica: Shared,
    pub children: Children,
    /// Each `x-daffy-agent` that named no log of this VM's agent.
    pub wrong: Arc<Mutex<Vec<String>>>,
    pub gateway: Arc<Gateway>,
    stop: Arc<AtomicBool>,
}

impl Fleet {
    /// Listens on a free loopback port; the replica goes in `dir`.
    ///
    /// # Errors
    ///
    /// The port or the directory cannot be made.
    pub fn start(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let listener = TcpListener::bind("127.0.0.1:0").context("cannot listen for fleetd")?;
        let url = format!("http://{}", listener.local_addr()?);
        let replica: Shared = Arc::default();
        let children: Children = Arc::default();
        let gateway = Gateway::start(dir)?;
        let stop = Arc::new(AtomicBool::new(false));
        let saved: Arc<Mutex<BTreeMap<String, u64>>> = Arc::default();
        let wrong: Arc<Mutex<Vec<String>>> = Arc::default();
        let s = stop.clone();
        let fleet = Served {
            replica: replica.clone(),
            children: children.clone(),
            wrong: wrong.clone(),
            gateway: gateway.clone(),
            saved,
            dir: dir.to_owned(),
        };
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                if s.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(conn) = conn else { continue };
                let fleet = fleet.clone();
                std::thread::spawn(move || serve(conn, &fleet));
            }
        });
        Ok(Self { url, replica, children, wrong, gateway, stop })
    }

    /// The `replica` row; `None` before the first accepted push.
    #[must_use]
    pub fn row(&self) -> Option<ReplicaRow> {
        hold(&self.replica).as_ref().and_then(|r| r.row().ok())
    }

    /// Whether the replica holds every event agentd last reported.
    #[must_use]
    pub fn caught_up(&self) -> bool {
        self.row().is_some_and(|r| r.replicated_seq > Seq(0) && r.replicated_seq == r.agent_seq)
    }
}

impl Drop for Fleet {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the accept loop so that it sees the stop.
        let _ = TcpStream::connect(self.url.trim_start_matches("http://"));
    }
}

/// What the routes reach.
#[derive(Clone)]
struct Served {
    replica: Shared,
    children: Children,
    wrong: Arc<Mutex<Vec<String>>>,
    gateway: Arc<Gateway>,
    /// The last version saved of each subagent's definition.
    saved: Arc<Mutex<BTreeMap<String, u64>>>,
    /// Where the replicas go.
    dir: std::path::PathBuf,
}

/// One request on `conn`; a broken one gets no answer.
fn serve(conn: TcpStream, fleet: &Served) {
    let Some(Request { method, path, headers, body }) = http::read(&conn) else { return };
    let (method, path_only) = (method.as_str(), path.as_str());
    // Invariant 8 of `core/children.md`: only the VM's agent or a
    // descendant; no header is the agent.
    let agent = headers.get(AGENT).map_or(CALLER, String::as_str);
    let child = agent.strip_prefix(CALLER).and_then(|rest| rest.strip_prefix('/'));
    let (status, answer) = match (method, path_only) {
        _ if agent != CALLER && child.is_none() => {
            hold(&fleet.wrong).push(format!("{method} {path_only}: {agent}"));
            (403, format!(r#"{{"error":"wrong_agent: x-daffy-agent {agent}"}}"#))
        }
        ("GET", "/v1/replica/state") if child.is_some() => child_state(&fleet.children, agent),
        ("GET", "/v1/replica/state") => state(&fleet.replica),
        ("POST", "/v1/replica") if child.is_some() => {
            child_push(&fleet.children, &fleet.dir, agent, &body)
        }
        ("POST", "/v1/replica") => {
            push(&fleet.replica, &fleet.dir.join(format!("{CALLER}.db")), &body)
        }
        ("PUT", route) if child.is_none() && route.starts_with("/v1/children/") => {
            save(&fleet.saved, route)
        }
        ("POST", CALL_PATH) => {
            fleet.gateway.call(&fleet.replica, &|name| headers.get(name).cloned(), &body)
        }
        _ => (
            503,
            r#"{"error":"the kill harness's fleetd has replica and call routes only"}"#.into(),
        ),
    };
    http::respond(conn, status, &answer);
}

fn json(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn state(replica: &Shared) -> (u16, String) {
    state_of(hold(replica).as_ref())
}

fn state_of(replica: Option<&Replica>) -> (u16, String) {
    let state = match replica.map(Replica::row) {
        None => State { epoch: None, replicated_seq: Seq(0), last_hash: Row::none_hash() },
        Some(Ok(row)) => row.state(),
        Some(Err(e)) => return (500, json(&serde_json::json!({"error": e.to_string()}))),
    };
    (200, json(&state))
}

pub fn child_state(children: &Children, agent: &str) -> (u16, String) {
    state_of(hold(children).get(agent))
}

/// `PUT /v1/children/<name>/definition`: the next version of `name`.
fn save(saved: &Mutex<BTreeMap<String, u64>>, route: &str) -> (u16, String) {
    let name = route.trim_start_matches("/v1/children/").trim_end_matches("/definition");
    let mut saved = hold(saved);
    let version = saved.entry(name.to_owned()).or_default();
    *version += 1;
    (200, json(&serde_json::json!({"version": *version})))
}

/// fleetd's `accept`: the first push that passes the checks makes the file.
fn push(replica: &Shared, path: &Path, body: &[u8]) -> (u16, String) {
    let mut held = hold(replica);
    accept(&mut held, CALLER, path, body)
}

/// [`push`] to the replica of the child `agent`, in `dir`.
pub fn child_push(children: &Children, dir: &Path, agent: &str, body: &[u8]) -> (u16, String) {
    let mut held = hold(children);
    let mut slot = held.remove(agent);
    let file = dir.join(format!("{}.db", agent.replace('/', "-")));
    let answer = accept(&mut slot, agent, &file, body);
    if let Some(r) = slot {
        held.insert(agent.to_owned(), r);
    }
    answer
}

/// fleetd's `accept` of `body` from `caller` into `slot`; the first push
/// that passes the checks makes the replica at `path`.
fn accept(slot: &mut Option<Replica>, caller: &str, path: &Path, body: &[u8]) -> (u16, String) {
    let push: Push = match serde_json::from_slice(body) {
        Ok(p) => p,
        Err(e) => return (400, json(&serde_json::json!({"error": e.to_string()}))),
    };
    let answer = (|| {
        let r = match slot {
            Some(r) => r,
            slot @ None => {
                Replica::check_new(caller, &push)?;
                let clock: Arc<dyn daffy_core::Clock> = Arc::new(daffy_core::SystemClock);
                slot.insert(Replica::create(path, push.epoch, clock)?)
            }
        };
        r.accept(caller, &push)
    })();
    match answer {
        Ok(a) => (200, json(&a)),
        Err(AcceptError::Refused(r)) => (409, json(&r)),
        Err(e @ AcceptError::Invalid(_)) => {
            (400, json(&serde_json::json!({"error": e.to_string()})))
        }
        Err(e) => (500, json(&serde_json::json!({"error": e.to_string()}))),
    }
}
