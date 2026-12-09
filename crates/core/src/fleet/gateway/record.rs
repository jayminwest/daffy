//! The record of each call, `gateway_calls` (`fleetd/gateway.md`, "Call"
//! check 3 and after): a key is `sent`, then `done` or `unknown`, and its
//! answer never changes once stored (invariant 3).

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use super::backends::Auth;
use super::check::kill_switch;
use super::{catalog, gate, grants};
use crate::Seq;
use crate::children::Kind;
use crate::codemode::gateway::{Answer, Call};
use crate::codemode::grants::GrantStatus;
use crate::codemode::{CallError, CallOutcome};
use crate::fleet::{FleetDb, FleetError, FleetTx, Result};
use crate::procedure::attribution::RunPath;
use crate::proxy::{Code, Refusal, Stop};

/// One call as fleetd got it, past checks 1 and 2.
#[derive(Debug, Clone, Copy)]
pub struct Claim<'a> {
    /// `<agent>/<epoch>/<step_id>/<n>`: [`crate::step::IdemKey::call`].
    pub key: &'a str,
    /// The caller's path (`x-daffy-agent`): the row's `agent`.
    pub agent: &'a str,
    pub step_id: Seq,
    pub n: u32,
    pub call: &'a Call,
    /// A procedure run's call (`fleetd/procedures.md`, "Model proxy and
    /// gateway"); `None` for an agent's.
    pub run: Option<RunClaim<'a>>,
}

/// What changes for a procedure run's call: no hold (a run is cancelled,
/// not held), `proc:<name>`'s grants alone (K8), and, for an agent call's
/// path, only `read_only` tools ([`reads_only`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunClaim<'a> {
    /// The run's procedure.
    pub procedure: &'a str,
}

/// Whether the caller at `path` may call only `read_only` tools (check 8):
/// a subsession (A19), or, for a run (`run`), an agent call's path
/// `run-<id>/c<n>-<k>` or `run-<id>/e<epoch>-c<n>-<k>` (K7). Each may run
/// again with new keys, so a write could run twice; its parent, or the
/// script's `execute`, makes every write. A subagent and an agent keep their writes.
#[must_use]
pub fn reads_only(path: &str, run: bool) -> bool {
    if run {
        matches!(RunPath::parse(path), Some(RunPath::Call { .. }))
    } else {
        Kind::of(path) == Kind::Subsession
    }
}

/// Where a claimed call goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub backend: String,
    /// The backend's URL.
    pub url: String,
    /// How fleetd reaches it: with the GitHub App's token or not.
    pub auth: Auth,
    /// The MCP tool name.
    pub name: String,
}

/// What [`claim`] decided.
#[derive(Debug, Clone, PartialEq)]
pub enum Claimed {
    /// The stored answer of the key, or the answer of check 6 or 7 (now
    /// stored `done`). No backend call.
    Answered(Answer),
    /// The key is `sent`: another request runs it. Wait for its row.
    InFlight,
    /// Checks 3-5 refuse: another `args_hash` for the key, the kill
    /// switch, a hold. No row is written.
    Refused(Refusal),
    /// Every check passed and the row is `sent`: send it to the backend.
    Send(Target),
}

/// What the backend did with a sent call (`fleetd/gateway.md`, "Call",
/// table).
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// A result with `isError` false: `structuredContent`, else the text.
    Ok(Value),
    /// A result with `isError` true: its text.
    ToolError(String),
    /// A connect failure: nothing was sent.
    NotSent(String),
    /// An HTTP error, a broken stream, or no answer in
    /// `gateway.call_timeout`: the call may have run.
    Unknown,
}

/// The stored answer of a row that is not `sent`.
fn stored(outcome: &str, result: &str) -> Result<Answer> {
    let bad = |e: serde_json::Error| FleetError::Storage { detail: format!("gateway_calls: {e}") };
    let outcome: CallOutcome =
        serde_json::from_value(Value::String(outcome.into())).map_err(bad)?;
    Ok(Answer { outcome, value: serde_json::from_str(result).map_err(bad)? })
}

/// `(args_hash, state, outcome, result)` of `key`.
type Row = (String, String, Option<String>, Option<String>);

fn row(db: &Connection, key: &str) -> Result<Option<Row>> {
    Ok(db
        .query_row(
            "SELECT args_hash, state, outcome, result FROM gateway_calls WHERE key = ?1",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?)
}

/// The answer of `key` once it is `done` or `unknown`; `None` while it is
/// `sent` or has no row.
///
/// # Errors
///
/// SQLite failures; a stored answer that does not decode.
pub fn answer_of(db: &Connection, key: &str) -> Result<Option<Answer>> {
    match row(db, key)? {
        Some((_, state, Some(outcome), Some(result))) if state != "sent" => {
            stored(&outcome, &result).map(Some)
        }
        _ => Ok(None),
    }
}

/// Checks 3-7 of `c`, and its row, in one transaction: a stored key
/// answers from its row, a refusal writes nothing, checks 6-7 store their
/// answer `done`, and a call that passes is stored `sent`.
///
/// # Errors
///
/// SQLite failures; a stored answer that does not decode.
pub fn claim(tx: &mut FleetTx<'_>, c: &Claim<'_>) -> Result<Claimed> {
    let db = tx.db();
    let hash = c.call.args_hash().to_string();
    if let Some((logged, state, outcome, result)) = row(db, c.key)? {
        if logged != hash {
            let text = format!(
                "call {} was sent with args_hash {logged}, not {hash}. Only the call agentd logged goes to a backend; if agentd sent it, report this as a bug",
                c.key
            );
            return Ok(Claimed::Refused(Refusal::new(Code::NotLogged, text)));
        }
        return match (state.as_str(), outcome, result) {
            ("sent", ..) => Ok(Claimed::InFlight),
            (_, Some(outcome), Some(result)) => stored(&outcome, &result).map(Claimed::Answered),
            _ => Err(FleetError::Storage { detail: format!("gateway_calls {}: no answer", c.key) }),
        };
    }
    let gated = if c.run.is_some() { kill_switch(db) } else { gate(db, c.agent) };
    match gated {
        Ok(()) => {}
        Err(Stop::Refused(r)) => return Ok(Claimed::Refused(r)),
        Err(Stop::Failed(why) | Stop::Pending(why)) => {
            return Err(FleetError::Storage { detail: why });
        }
    }
    let tool = &c.call.tool;
    let procedure = c.run.map(|r| r.procedure);
    let reads_only = reads_only(c.agent, c.run.is_some());
    let failed = match catalog::entry(db, tool)? {
        None => CallError::UnknownTool { tool: tool.clone() },
        Some(catalog::Entry { backend, gone_at: Some(since), .. }) => {
            CallError::Gone { tool: tool.clone(), backend, since }
        }
        Some(e) => match grants::status_for(&grants::of_caller(db, c.agent, procedure)?, tool) {
            (_, GrantStatus::Granted) if reads_only && !e.read_only => {
                CallError::Writes { tool: tool.clone() }
            }
            (_, GrantStatus::Granted) => {
                insert(tx, c, &hash, "sent", None, None)?;
                let to = Target { backend: e.backend, url: e.url, auth: e.auth, name: e.name };
                return Ok(Claimed::Send(to));
            }
            (agent, GrantStatus::NotGranted) => {
                CallError::NotGranted { tool: tool.clone(), agent: agent.into() }
            }
            (_, GrantStatus::Revoked(revoke)) => CallError::Revoked { tool: tool.clone(), revoke },
        },
    };
    let answer = Answer::failed(&failed);
    insert(tx, c, &hash, "done", Some(&answer), Some(0))?;
    Ok(Claimed::Answered(answer))
}

fn insert(
    tx: &FleetTx<'_>,
    c: &Claim<'_>,
    hash: &str,
    state: &str,
    answer: Option<&Answer>,
    duration_ms: Option<i64>,
) -> Result<()> {
    let step = i64::try_from(c.step_id.get()).unwrap_or(i64::MAX);
    tx.db().execute(
        "INSERT INTO gateway_calls
           (key, agent, step_id, n, tool, args_hash, started_at, state, outcome, result, duration_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            c.key,
            c.agent,
            step,
            c.n,
            c.call.tool,
            hash,
            tx.now().as_millis(),
            state,
            answer.map(|a| a.outcome.as_str()),
            answer.map(|a| a.value.to_string()),
            duration_ms,
        ],
    )?;
    Ok(())
}

/// `value` within `max` bytes: a longer value becomes its text (a
/// string's own, else its JSON) cut on a character boundary, then the cut
/// marker of `core/log.md`, "Blobs". fleetd keeps no full output.
fn cap(value: Value, max: u64) -> Value {
    let text = match &value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let max = usize::try_from(max).unwrap_or(usize::MAX);
    if text.len() <= max {
        return value;
    }
    let at = text.floor_char_boundary(max);
    Value::String(format!(
        "{}\n[cut: showed {at} of {} bytes. Full output: not kept by fleetd]",
        &text[..at],
        text.len()
    ))
}

/// Stores the backend's `reply` to the `sent` call `c`, sent to `to`,
/// with its result capped at `max_result` bytes, and returns the key's
/// answer. A key that is no longer `sent` keeps its answer, and that one
/// is returned (invariant 3).
///
/// # Errors
///
/// SQLite failures; a key with no row.
pub fn finish(
    db: &Connection,
    c: &Claim<'_>,
    to: &Target,
    reply: Reply,
    duration_ms: u64,
    max_result: u64,
) -> Result<Answer> {
    let (key, n, tool) = (c.key, c.n, c.call.tool.as_str());
    let (state, answer) = match reply {
        Reply::Ok(v) => ("done", Answer::ok(cap(v, max_result))),
        Reply::ToolError(text) => {
            let text = match cap(Value::String(text), max_result) {
                Value::String(t) => t,
                other => other.to_string(),
            };
            ("done", Answer::failed(&CallError::ToolError { text }))
        }
        Reply::NotSent(error) => (
            "done",
            Answer::failed(&CallError::BackendFailed { backend: to.backend.clone(), error }),
        ),
        Reply::Unknown => ("unknown", Answer::failed(&CallError::Unknown { n, tool: tool.into() })),
    };
    db.execute(
        "UPDATE gateway_calls SET state = ?2, outcome = ?3, result = ?4, duration_ms = ?5
         WHERE key = ?1 AND state = 'sent'",
        params![
            key,
            state,
            answer.outcome.as_str(),
            answer.value.to_string(),
            i64::try_from(duration_ms).unwrap_or(i64::MAX)
        ],
    )?;
    answer_of(db, key)?
        .ok_or_else(|| FleetError::Storage { detail: format!("gateway_calls {key}: no answer") })
}

/// Start step 3: every `sent` row becomes `unknown`, since fleetd stopped
/// with the call in flight.
///
/// # Errors
///
/// SQLite failures. Nothing is written then.
pub fn recover(db: &mut FleetDb) -> Result<()> {
    db.transaction(|tx| {
        let mut stmt = tx
            .db()
            .prepare_cached("SELECT key, n, tool FROM gateway_calls WHERE state = 'sent'")?;
        let sent: Vec<(String, u32, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        for (key, n, tool) in sent {
            let answer = Answer::failed(&CallError::Unknown { n, tool });
            tx.db().execute(
                "UPDATE gateway_calls SET state = 'unknown', outcome = ?2, result = ?3
                 WHERE key = ?1",
                params![key, answer.outcome.as_str(), answer.value.to_string()],
            )?;
        }
        Ok(())
    })
}
