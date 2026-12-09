//! Notify (`fleetd/procedures.md`, "Notify"): what fleetd does when a
//! run ends, for each target of its version's `notify` under its status.
//!
//! - `operator`: a `fleet_events` row [`ProcPush`], which the alert
//!   pusher (`fleet::supervision::alerts`) sends through the `notify`
//!   integration as it does an `alert` row: once, retried until it
//!   arrives, at most one per procedure and status per
//!   `supervision.alert_quiet` (daffy-c785a4).
//! - `agent:<name>`: an `inbound` row of family [`FAMILY`], which the
//!   agent's inbound task turns into an inbox item ([`item`]).
//! - A run that ends `failed` also writes an `alert` row `proc_failed`
//!   ([`ProcFailed`]), whatever `notify` says. The alert pusher does not
//!   push it: `notify.failed` decides, so a failed run is one push at most.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::runner::RunEnded;
use super::{ProcedureError, get, run};
use crate::Timestamp;
use crate::children::cut_tokens;
use crate::fleet::definitions;
use crate::fleet::{Actor, AgentName, FleetError, FleetKind, FleetTx, inbound};
use crate::log::Source;
use crate::log::payloads::InboxItem;
use crate::procedure::Target;
use crate::procedure::journal::RunId;

type Result<T> = std::result::Result<T, ProcedureError>;

/// The inbound and inbox family of a run's notice.
pub const FAMILY: &str = "procedure";
/// The alert code of a run that failed.
pub const PROC_FAILED: &str = "proc_failed";
/// The characters of a result an operator push shows.
const PUSH_RESULT: usize = 500;

/// An `alert` row `proc_failed`: an [`crate::fleet::Alert`] with the run,
/// so a `trigger.fleet` on it knows the run's depth ("Loops").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcFailed {
    pub code: String,
    pub text: String,
    pub procedure: String,
    pub run: RunId,
    pub error_code: String,
}

impl FleetKind for ProcFailed {
    const KIND: &'static str = "alert";
    const V: u32 = 1;
}

/// A `fleet_events` row `proc_push` (no agent): a push to the operator
/// about a run that ended, for the alert pusher to send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcPush {
    pub procedure: String,
    pub run: RunId,
    pub status: String,
    /// `daffy proc <name>: <status>`.
    pub title: String,
    /// `run <id>: <error, or the first 500 characters of the result>.
    /// <dashboardUrl>/runs/<id>`.
    pub body: String,
}

impl FleetKind for ProcPush {
    const KIND: &'static str = "proc_push";
    const V: u32 = 1;
}

/// What a run's end notified.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Notified {
    /// Whether it wrote a [`ProcPush`] row.
    pub push: bool,
    /// The agents that got an `inbound` row.
    pub agents: Vec<String>,
    /// `agent:<name>` targets that are no agent of the fleet: skipped.
    pub skipped: Vec<String>,
}

/// Notifies the targets of run `ended`, in `tx` (`dashboard`: the
/// dashboard's URL, for the links).
///
/// # Errors
///
/// SQLite failures; a run or a version that is not readable.
pub fn ended(tx: &mut FleetTx<'_>, ended: &RunEnded, dashboard: &str) -> Result<Notified> {
    let r = run(tx.db(), ended.run.0)?;
    let link = format!("{dashboard}/runs/{}", r.run);
    let error = match (&r.error_code, &r.error) {
        (Some(code), Some(e)) => Some(format!("{code}: {e}")),
        (Some(code), None) => Some(code.clone()),
        _ => None,
    };
    if r.status == "failed" {
        let alert = ProcFailed {
            code: PROC_FAILED.into(),
            text: format!(
                "procedure {} run {} failed: {}. See {link}.",
                r.procedure,
                r.run,
                error.as_deref().unwrap_or("no error")
            ),
            procedure: r.procedure.clone(),
            run: ended.run,
            error_code: r.error_code.clone().unwrap_or_default(),
        };
        tx.append(&Actor::Fleetd, None, &alert)?;
    }
    let notify = get(tx.db(), &r.procedure, r.version)?.meta.notify;
    let targets = match r.status.as_str() {
        "succeeded" => notify.succeeded,
        "failed" => notify.failed,
        _ => notify.cancelled,
    };
    let result = r.result.as_ref().map(Value::to_string);
    let mut out = Notified::default();
    for target in targets {
        match target {
            Target::Operator => {
                let what = error.clone().unwrap_or_else(|| {
                    let res = result.as_deref().unwrap_or("null");
                    res.chars().take(PUSH_RESULT).collect()
                });
                let push = ProcPush {
                    procedure: r.procedure.clone(),
                    run: ended.run,
                    status: r.status.clone(),
                    title: format!("daffy proc {}: {}", r.procedure, r.status),
                    body: format!("run {}: {what}. {link}", r.run),
                };
                tx.append(&Actor::Fleetd, None, &push)?;
                out.push = true;
            }
            Target::Agent(agent) => {
                let mut item = Map::new();
                item.insert("run".into(), json!(r.run));
                item.insert("procedure".into(), json!(r.procedure));
                item.insert("status".into(), json!(r.status));
                item.insert("ended_at".into(), json!(r.ended_at.unwrap_or(tx.now())));
                if let Some(code) = &r.error_code {
                    item.insert("error_code".into(), json!(code));
                }
                if let Some(e) = &r.error {
                    item.insert("error".into(), json!(e));
                }
                let Some(cut) = cut_result(tx, &agent, result.as_deref())? else {
                    out.skipped.push(agent.to_string());
                    continue;
                };
                if let Some((text, was_cut)) = cut {
                    item.insert("result".into(), json!(text));
                    if was_cut {
                        item.insert("cut".into(), json!(true));
                    }
                }
                inbound::enqueue(tx.db(), agent.as_str(), FAMILY, &Value::Object(item), tx.now())?;
                out.agents.push(agent.to_string());
            }
        }
    }
    Ok(out)
}

/// The result as `agent` gets it: cut at its `children.result_max` tokens
/// (A22), and whether it was. `None` when `agent` is no agent of the fleet.
type Cut = Option<Option<(String, bool)>>;

fn cut_result(tx: &FleetTx<'_>, agent: &AgentName, result: Option<&str>) -> Result<Cut> {
    let known = definitions::is_agent(tx.db(), agent)
        .map_err(|e| FleetError::Storage { detail: e.to_string() })?;
    if !known {
        return Ok(None);
    }
    let Some(result) = result else { return Ok(Some(None)) };
    let def = definitions::latest(tx.db(), agent.clone())
        .ok()
        .and_then(|v| definitions::check(agent.as_str(), &v.text).ok());
    let Some(def) = def else { return Ok(Some(Some((result.to_owned(), false)))) };
    Ok(Some(Some(match cut_tokens(result, def.children.result_max, &def.provider) {
        None => (result.to_owned(), false),
        Some(cut) => {
            let mut out = result[..cut.at].to_owned();
            let _ = write!(out, "\n[cut: {} of {} tokens shown.]", cut.shown, cut.total);
            (out, true)
        }
    })))
}

/// The inbox item of an `inbound` row of family [`FAMILY`]: source
/// `procedure:<name>`, dedupe key `procedure:<run>:<ended_at>` (a resumed
/// run can end again), meta `{run, procedure, status, error_code?, cut?}`.
///
/// # Errors
///
/// An event with no run, procedure or status.
pub fn item(event: &Value) -> std::result::Result<InboxItem, String> {
    let (Some(run), Some(name), Some(status)) =
        (event["run"].as_u64(), event["procedure"].as_str(), event["status"].as_str())
    else {
        return Err("the procedure notice has no run, procedure or status".into());
    };
    let ended_at = Timestamp(event["ended_at"].as_i64().unwrap_or_default());
    let mut body = format!("procedure {name} run {run} {status}");
    match (event["error_code"].as_str(), event["error"].as_str()) {
        (Some(code), Some(e)) => {
            let _ = write!(body, ": {code}: {e}");
        }
        (Some(code), None) => {
            let _ = write!(body, ": {code}");
        }
        _ => {}
    }
    body.push('.');
    if let Some(result) = event["result"].as_str() {
        let _ = write!(body, "\nResult: {result}");
    }
    let mut meta = json!({ "run": run, "procedure": name, "status": status });
    if let Some(code) = event["error_code"].as_str() {
        meta["error_code"] = json!(code);
    }
    if event["cut"] == json!(true) {
        meta["cut"] = json!(true);
    }
    Ok(InboxItem {
        source: Source::new(format!("{FAMILY}:{name}")),
        sender: Some("fleetd".into()),
        sent_at: ended_at,
        dedupe_key: format!("{FAMILY}:{run}:{}", ended_at.as_millis()),
        body,
        meta,
        ambient: false,
    })
}
