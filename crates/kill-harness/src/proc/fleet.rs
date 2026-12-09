//! The fake fleetd of a procedure run: fleetd's runner API (`fleetd/
//! procedures.md`, "Runner API") on a `fleet.db` of its own, through the
//! core that fleetd uses (`fleet::procedures::runner`), and the gateway's
//! call route for the script's `execute`: check 2 on the journal
//! (`procedure::attribution::execute_logged`), the record of each key
//! (`gateway::claim`, `gateway::finish`) and the harness's fake backend.
//! Every request is the run's current pass: one runner lives at a time.
//! An agent call's log replicates as fleetd's replica routes take it.
//! Every other route answers 503.

use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, anyhow};
use daffy_core::codemode::gateway::{CALL, CALL_PATH, Call};
use daffy_core::codemode::grants::Pattern;
use daffy_core::fleet::gateway::{self, Claim, Claimed, Reply, RunClaim, catalog, grants};
use daffy_core::fleet::procedures::runner::{self, Reported};
use daffy_core::fleet::procedures::{self as procs, ProcedureError, Rules};
use daffy_core::fleet::{Actor, AgentName, BASE, FleetDb, definitions};
use daffy_core::procedure::journal::RunId;
use daffy_core::procedure::wire::{
    CALLS_PATH, CallDone, END_PATH, HEARTBEAT_PATH, Heartbeat, LOGS_PATH, RUN_PATH, Report, RunEnd,
};
use daffy_core::procedure::{attribution, passes, runs};
use daffy_core::proxy::AGENT;
use daffy_core::step::IdemKey;
use daffy_core::{Hash, Seq};
use serde_json::{Value, json};

use crate::fleet::{Children, child_push, child_state, hold};
use crate::gateway::BACKEND;
use crate::http::{self, Request};

/// The procedure's name.
pub const NAME: &str = "kill";
/// The base agent of its agent calls.
const WORKER: &str = "worker";
const WORKER_DEF: &str = "name = \"worker\"\nidentity = \"You answer once.\"\n\
                          model = \"anthropic/claude-haiku-4.5\"\nprovider.upstream = \"amazon-bedrock\"\n";
/// The heartbeat the runner is given.
const HEARTBEAT_MS: u64 = 500;
/// `daffy.fleet.proc.maxResult`.
const MAX_RESULT: usize = 64 << 10;
/// Every run's seed: a run with no kill gives one result.
pub const SEED: [u8; 32] = [7; 32];

/// One `execute` that reached the backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub key: String,
    pub epoch: u32,
    pub tool: String,
    pub args_hash: Hash,
}

/// What the gateway saw, for the checker.
#[derive(Default)]
pub struct Seen {
    pub sent: Vec<Sent>,
    /// `execute`s that arrived again: answered from the record.
    pub resent: u32,
    /// Broken invariants, one line each.
    pub errors: Vec<String>,
}

pub struct ProcFleet {
    /// `http://127.0.0.1:<port>`, for `agentd proc --fleetd`.
    pub url: String,
    pub db: Arc<Mutex<FleetDb>>,
    /// The run and its current pass.
    pub current: Arc<Mutex<(RunId, u32)>>,
    pub seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
}

#[derive(Clone)]
struct Served {
    /// The replica of each agent call's log, by its path.
    calls: Children,
    dir: std::path::PathBuf,
    db: Arc<Mutex<FleetDb>>,
    current: Arc<Mutex<(RunId, u32)>>,
    seen: Arc<Mutex<Seen>>,
}

impl ProcFleet {
    /// A `fleet.db` in `dir` with the worker agent, the procedure
    /// `script`, the backend and `proc:kill`'s grant of it, and one run
    /// queued; listening on a free loopback port.
    ///
    /// # Errors
    ///
    /// The DB or the port cannot be made, or the procedure is not valid.
    pub fn start(dir: &std::path::Path, script: &str) -> Result<Self> {
        let clock: Arc<dyn daffy_core::Clock> = Arc::new(daffy_core::SystemClock);
        let mut db = FleetDb::open(&dir.join("fleet.db"), clock)?;
        db.migrate(&[
            BASE,
            definitions::SCHEMA,
            procs::SCHEMA,
            runs::SCHEMA,
            passes::SCHEMA,
            procs::caps::SCHEMA,
            gateway::SCHEMA,
        ])?;
        let worker = AgentName::parse(WORKER).map_err(|e| anyhow!("{e}"))?;
        definitions::add(&mut db, worker, WORKER_DEF, "operator", "")?;
        procs::add(&mut db, NAME, script, &Actor::Operator, "", &Rules::default())
            .map_err(|e| anyhow!("the kill procedure: {e}"))?;
        let all = Pattern::parse(&format!("{BACKEND}.*")).map_err(|e| anyhow!("{e}"))?;
        db.transaction(|tx| {
            catalog::add_backend(tx, BACKEND, "https://kill.int.exe.xyz/mcp/", &Actor::Operator)?;
            catalog::refreshed(tx, BACKEND, &crate::gateway::tools(), &Actor::Fleetd)?;
            grants::grant(tx, &format!("proc:{NAME}"), &all, &Actor::Operator).map(|_| ())
        })?;
        let start = procs::Start {
            procedure: NAME,
            trigger: "manual",
            actor: &Actor::Operator,
            input: json!({ "args": {} }),
            depth: 0,
            seed: SEED,
        };
        let run = procs::queue(&mut db, &start, 4).map_err(|e| anyhow!("{e}"))?;
        std::fs::create_dir_all(dir.join("replicas"))?;
        let listener = TcpListener::bind("127.0.0.1:0").context("cannot listen for fleetd")?;
        let url = format!("http://{}", listener.local_addr()?);
        let served = Served {
            calls: Children::default(),
            dir: dir.join("replicas"),
            db: Arc::new(Mutex::new(db)),
            current: Arc::new(Mutex::new((run, 0))),
            seen: Arc::default(),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let (s, fleet) = (stop.clone(), served.clone());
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
        Ok(Self { url, db: served.db, current: served.current, seen: served.seen, stop })
    }

    /// The run.
    #[must_use]
    pub fn run(&self) -> RunId {
        hold(&self.current).0
    }

    /// Starts the run's next pass, as the dispatch does: its number.
    ///
    /// # Errors
    ///
    /// The run is not queued, or the DB failed.
    pub fn next_pass(&self) -> Result<u32> {
        let run = self.run();
        let mut db = hold(&self.db);
        let epoch = runs::epoch(db.db(), run)?;
        let pass = db
            .transaction(|tx| passes::start(tx, run, epoch, "kill", 8))?
            .map_err(|_| anyhow!("no slot for run {}", run.0))?
            .pass;
        if !procs::starting(&mut db, run, pass).map_err(|e| anyhow!("{e}"))? {
            return Err(anyhow!("run {} was not queued for pass {pass}", run.0));
        }
        hold(&self.current).1 = pass;
        Ok(pass)
    }

    /// The run's current epoch: 1, + 1 for each restart.
    ///
    /// # Errors
    ///
    /// The DB failed.
    pub fn epoch(&self) -> Result<u32> {
        Ok(runs::epoch(hold(&self.db).db(), self.run())?)
    }

    /// The current pass was killed: it is lost, and the run queued again
    /// (`on_lost` resume, or restart in a new epoch), or failed.
    ///
    /// # Errors
    ///
    /// The DB failed.
    pub fn lose(&self, why: &str) -> Result<()> {
        let (run, pass) = *hold(&self.current);
        let mut db = hold(&self.db);
        runner::lose(&mut db, run, pass, passes::End::Lost, why).map_err(|e| anyhow!("{e}"))?;
        Ok(())
    }
}

impl Drop for ProcFleet {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.url.trim_start_matches("http://"));
    }
}

fn serve(conn: TcpStream, fleet: &Served) {
    let Some(req) = http::read(&conn) else { return };
    let (status, answer) = route(fleet, &req).unwrap_or_else(|e| failed(&e));
    http::respond(conn, status, &answer);
}

type Answer = (u16, String);

fn ok(v: &impl serde::Serialize) -> Answer {
    (200, serde_json::to_string(v).unwrap_or_default())
}

fn failed(e: &ProcedureError) -> Answer {
    let status = if ["stale_pass", "run_ended"].contains(&e.code()) { 409 } else { 400 };
    (status, json!({ "error": e.to_string(), "code": e.code() }).to_string())
}

fn body<T: serde::de::DeserializeOwned>(req: &Request) -> std::result::Result<T, ProcedureError> {
    serde_json::from_slice(&req.body)
        .map_err(|e| ProcedureError::refused("invalid", e.to_string(), ""))
}

fn route(fleet: &Served, req: &Request) -> std::result::Result<Answer, ProcedureError> {
    // An agent call's log replicates as its path (`RunPath`): an epoch's own.
    let agent = req.headers.get(AGENT).cloned().unwrap_or_default();
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/v1/replica/state") => return Ok(child_state(&fleet.calls, &agent)),
        ("POST", "/v1/replica") => {
            return Ok(child_push(&fleet.calls, &fleet.dir, &agent, &req.body));
        }
        _ => {}
    }
    let (run, pass) = *hold(&fleet.current);
    let mut db = hold(&fleet.db);
    let db = &mut *db;
    let call_n = req.path.strip_prefix(CALLS_PATH).and_then(|p| p.strip_prefix('/'));
    match (req.method.as_str(), req.path.as_str(), call_n) {
        ("GET", RUN_PATH, _) => Ok(ok(&runner::take(db, run, pass, HEARTBEAT_MS)?)),
        ("POST", HEARTBEAT_PATH, _) => {
            let h: Heartbeat = body(req)?;
            runner::beat(db, run, pass, &h.runtime)?;
            Ok(ok(&json!({})))
        }
        ("POST", LOGS_PATH, _) => Ok(ok(&json!({}))),
        ("POST", END_PATH, _) => {
            let end: RunEnd = body(req)?;
            runner::end(db, run, pass, &end, MAX_RESULT)?;
            Ok(ok(&json!({})))
        }
        ("POST", _, Some(rest)) if rest.ends_with("/done") => {
            let n = rest.trim_end_matches("/done").parse().unwrap_or(0);
            let done: CallDone = body(req)?;
            Ok(ok(&runner::call_done(db, run, pass, n, &done, MAX_RESULT)?))
        }
        ("POST", _, Some(n)) => {
            let report: Report = body(req)?;
            match runner::report(db, run, pass, n.parse().unwrap_or(0), &report)? {
                Reported::Decided(d) => Ok(ok(&d)),
                Reported::Failed { code, message, .. } => {
                    Ok((409, json!({ "error": message, "code": code }).to_string()))
                }
            }
        }
        ("POST", CALL_PATH, _) => Ok(execute(db, &fleet.seen, run, req)),
        _ => Ok((
            503,
            r#"{"error":"the kill harness's fleetd has runner and call routes only"}"#.into(),
        )),
    }
}

/// The script's `execute` of call `n`: check 2 on the journal, then the
/// record of its key `run-<id>/<epoch>/0/<n>`.
fn execute(db: &mut FleetDb, seen: &Mutex<Seen>, run: RunId, req: &Request) -> Answer {
    let agent = format!("run-{}", run.0);
    let n: Option<u32> = req.headers.get(CALL).and_then(|v| v.trim().parse().ok());
    let (Some(n), Ok(call)) = (n, serde_json::from_slice::<Call>(&req.body)) else {
        return (400, r#"{"error":"a tool call needs its call header and body"}"#.into());
    };
    if req.headers.get(AGENT) != Some(&agent) {
        return (403, json!({ "error": "not the run's script" }).to_string());
    }
    let Ok(epoch) = runs::epoch(db.db(), run) else { return (503, "{}".into()) };
    match attribution::execute_logged(db.db(), run, epoch, n, &call.tool, &call.args) {
        Ok(None) => {}
        Ok(Some(missing)) => {
            hold(seen).errors.push(format!("execute {n} reached the gateway unlogged: {missing}"));
            return (403, json!({ "error": missing }).to_string());
        }
        Err(e) => return (503, json!({ "error": e.to_string() }).to_string()),
    }
    let key = IdemKey::step(&agent, u64::from(epoch), Seq(0)).call(n);
    let run_claim = RunClaim { procedure: NAME };
    let claim =
        Claim { key: &key, agent: &agent, step_id: Seq(0), n, call: &call, run: Some(run_claim) };
    let answer = match db.transaction(|tx| gateway::claim(tx, &claim)) {
        Err(e) => return (503, json!({ "error": e.to_string() }).to_string()),
        Ok(Claimed::Refused(r)) => return (403, r.body().to_string()),
        Ok(Claimed::InFlight) => return (503, json!({ "error": "in flight" }).to_string()),
        Ok(Claimed::Answered(a)) => {
            hold(seen).resent += 1;
            a
        }
        Ok(Claimed::Send(to)) => {
            let reply: Reply = crate::gateway::backend(&to.name, &call.args);
            hold(seen).sent.push(Sent {
                key: key.clone(),
                epoch,
                tool: call.tool.clone(),
                args_hash: call.args_hash(),
            });
            match gateway::finish(db.db(), &claim, &to, reply, 0, 64 << 10) {
                Ok(a) => a,
                Err(e) => return (503, json!({ "error": e.to_string() }).to_string()),
            }
        }
    };
    (200, serde_json::to_string(&answer).unwrap_or_default())
}

/// The run's `status`, `result` and `error`.
///
/// # Errors
///
/// The DB failed.
pub fn outcome(fleet: &ProcFleet) -> Result<(String, Option<Value>, Option<String>)> {
    let r = procs::run(hold(&fleet.db).db(), fleet.run().0).map_err(|e| anyhow!("{e}"))?;
    Ok((r.status, r.result, r.error))
}
