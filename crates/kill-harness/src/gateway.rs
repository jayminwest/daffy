//! The fake fleetd's gateway: `POST /v1/tools/call` (`fleetd/gateway.md`,
//! "Call") on the core that fleetd uses. Check 2 ([`gateway::logged`]) runs
//! on the run's replica, checks 3-7 and the record of each key
//! ([`gateway::claim`], [`gateway::finish`]) on a `fleet.db` of its own,
//! and a fake backend answers in place of an MCP server. It lives in the
//! harness, so its record outlives each kill of agentd.
//!
//! It also keeps what the checker asserts (`core/codemode.md`, "Tests", M5
//! test 4): every request, every call that reached the backend, and each
//! call that arrived before its `gateway_call_started` was in the replica
//! (invariant 1). agentd sends a call only once the replica has its
//! `gateway_call_started`, so check 2 never waits here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use daffy_core::codemode::gateway::{ATTEMPT, Answer, CALL, Call, STEP};
use daffy_core::codemode::grants::Pattern;
use daffy_core::fleet::gateway::{self, Claim, Claimed, Logged, Missing, Reply, catalog, grants};
use daffy_core::fleet::{Actor, BASE, FleetDb};
use daffy_core::proxy::{Refusal, Stop};
use daffy_core::step::IdemKey;
use daffy_core::{Hash, Seq};
use serde_json::{Value, json};

use crate::fleet::{CALLER, Shared, hold};

/// The fake backend: its tools are `kill.<name>`.
pub const BACKEND: &str = "kill";
/// Its URL in `tool_backends`; nothing is sent there.
const URL: &str = "https://kill.int.exe.xyz/mcp/";
/// `gateway.max_result`.
const MAX_RESULT: u64 = 64 << 10;

/// The backend's tools, as its `tools/list` would give them.
pub fn tools() -> Vec<catalog::Tool> {
    let tool = |name: &str, description: &str| catalog::Tool {
        name: name.into(),
        description: description.into(),
        input_schema: json!({"type": "object"}),
        read_only: false,
    };
    vec![
        tool("add", "The sum of a and b."),
        tool("echo", "Gives text back."),
        tool("fail", "Fails with the text of why."),
    ]
}

/// The backend's answer to `name` with `args`: a function of them alone,
/// so a run with no kill gives the same results.
pub fn backend(name: &str, args: &Value) -> Reply {
    match name {
        "add" => {
            Reply::Ok(json!(args["a"].as_i64().unwrap_or(0) + args["b"].as_i64().unwrap_or(0)))
        }
        "echo" => Reply::Ok(args["text"].clone()),
        _ => Reply::ToolError(args["why"].as_str().unwrap_or("failed").to_owned()),
    }
}

/// One request to the call route, as its headers name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arrival {
    pub step_id: Seq,
    pub attempt: u32,
    pub n: u32,
}

/// One call that reached the backend.
#[derive(Debug, Clone, PartialEq)]
pub struct Sent {
    pub key: String,
    pub step_id: Seq,
    pub n: u32,
    pub tool: String,
    pub args_hash: Hash,
}

/// What the gateway saw, for the checker.
#[derive(Default)]
pub struct Seen {
    /// Every request with valid headers and body, in order.
    pub arrivals: Vec<Arrival>,
    /// Every call sent to the backend, in order.
    pub sent: Vec<Sent>,
    /// The 200 answer of each `(step_id, n)`.
    pub answers: BTreeMap<(Seq, u32), Answer>,
    /// Broken invariants, one line each.
    pub errors: Vec<String>,
}

pub struct Gateway {
    fleet: Mutex<FleetDb>,
    pub seen: Mutex<Seen>,
}

/// The status and body of one answer; a refusal carries `x-daffy-refused`.
pub type Response = (u16, String);

impl Gateway {
    /// A `fleet.db` in `dir` with the backend, its catalog, and a grant of
    /// every tool to the agent.
    ///
    /// # Errors
    ///
    /// The DB cannot be made.
    pub fn start(dir: &Path) -> Result<Arc<Self>> {
        let clock: Arc<dyn daffy_core::Clock> = Arc::new(daffy_core::SystemClock);
        let mut fleet = FleetDb::open(&dir.join("fleet.db"), clock)?;
        fleet.migrate(&[BASE, gateway::SCHEMA])?;
        let all = Pattern::parse(&format!("{BACKEND}.*")).map_err(|e| anyhow!("{e}"))?;
        fleet.transaction(|tx| {
            catalog::add_backend(tx, BACKEND, URL, &Actor::Operator)?;
            catalog::refreshed(tx, BACKEND, &tools(), &Actor::Fleetd)?;
            grants::grant(tx, CALLER, &all, &Actor::Operator).map(|_| ())
        })?;
        Ok(Arc::new(Self { fleet: Mutex::new(fleet), seen: Mutex::default() }))
    }

    /// `POST /v1/tools/call`: `header` reads one request header.
    pub fn call(
        &self,
        replica: &Shared,
        header: &dyn Fn(&str) -> Option<String>,
        body: &[u8],
    ) -> Response {
        let num = |name: &str| header(name).and_then(|v| v.trim().parse::<u64>().ok());
        let (Some(step), Some(attempt), Some(n)) = (
            num(STEP),
            num(ATTEMPT).and_then(|a| u32::try_from(a).ok()),
            num(CALL).and_then(|n| u32::try_from(n).ok()),
        ) else {
            return error(400, "a tool call needs the step, attempt and call headers");
        };
        let call: Call = match serde_json::from_slice(body) {
            Ok(c) => c,
            Err(e) => return error(400, &format!("bad tool call body: {e}")),
        };
        let step_id = Seq(step);
        hold(&self.seen).arrivals.push(Arrival { step_id, attempt, n });
        let epoch = match self.logged(replica, step_id, n, &call) {
            Ok(epoch) => epoch,
            Err(why) => return stopped(why),
        };
        let key = IdemKey::step(CALLER, epoch, step_id).call(n);
        let claim = Claim { key: &key, agent: CALLER, step_id, n, call: &call, run: None };
        let mut fleet = hold(&self.fleet);
        let answer = match fleet.transaction(|tx| gateway::claim(tx, &claim)) {
            Err(e) => return error(503, &e.to_string()),
            Ok(Claimed::Refused(r)) => return refused(&r),
            // One lock holds a claim to its finish: no key stays `sent`.
            Ok(Claimed::InFlight) => return error(503, &format!("{key} is in flight")),
            Ok(Claimed::Answered(a)) => a,
            Ok(Claimed::Send(to)) => {
                let reply = backend(&to.name, &call.args);
                hold(&self.seen).sent.push(Sent {
                    key: key.clone(),
                    step_id,
                    n,
                    tool: call.tool.clone(),
                    args_hash: call.args_hash(),
                });
                match gateway::finish(fleet.db(), &claim, &to, reply, 0, MAX_RESULT) {
                    Ok(a) => a,
                    Err(e) => return error(503, &e.to_string()),
                }
            }
        };
        let mut seen = hold(&self.seen);
        if let Some(old) = seen.answers.insert((step_id, n), answer.clone())
            && old != answer
        {
            seen.errors
                .push(format!("gateway invariant 3: {key} was answered {old:?}, then {answer:?}"));
        }
        (200, serde_json::to_string(&answer).unwrap_or_default())
    }

    /// Requests for a `(step_id, n)` that had come before: calls agentd
    /// sent again after a kill, answered from the record.
    #[must_use]
    pub fn resent(&self) -> u32 {
        let seen = hold(&self.seen);
        let calls: BTreeSet<(Seq, u32)> = seen.arrivals.iter().map(|a| (a.step_id, a.n)).collect();
        u32::try_from(seen.arrivals.len() - calls.len()).unwrap_or(u32::MAX)
    }

    /// Check 2 on the replica: its epoch. A call whose
    /// `gateway_call_started` is not there breaks invariant 1.
    fn logged(&self, replica: &Shared, step_id: Seq, n: u32, call: &Call) -> Result<u64, Stop> {
        let mut held = hold(replica);
        let Some(r) = held.as_mut() else {
            return Err(self.early(step_id, n, "there is no replica yet"));
        };
        match gateway::logged(r.store().db(), CALLER, step_id, n, call)? {
            Logged::Yes { epoch } => Ok(epoch),
            Logged::NotYet(missing) => Err(self.early(step_id, n, &missing.text)),
        }
    }

    /// Call `n` of step `step_id` arrived before its `gateway_call_started`
    /// was replicated: refuse `not_logged`, so the step ends.
    fn early(&self, step_id: Seq, n: u32, why: &str) -> Stop {
        let text = format!(
            "codemode invariant 1: call {n} of step {step_id} reached the gateway before its \
             gateway_call_started was in the replica: {why}"
        );
        hold(&self.seen).errors.push(text.clone());
        Missing { behind: false, text }.stop()
    }
}

fn error(status: u16, text: &str) -> Response {
    (status, json!({"error": text}).to_string())
}

fn refused(r: &Refusal) -> Response {
    (403, r.body().to_string())
}

fn stopped(stop: Stop) -> Response {
    match stop {
        Stop::Refused(r) => refused(&r),
        Stop::Failed(why) | Stop::Pending(why) => error(503, &why),
    }
}

#[cfg(test)]
#[path = "gateway_tests.rs"]
mod tests;
