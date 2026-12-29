//! The operator's ops behind `daffy fleet` (`fleetd/supervision.md`,
//! "Commands"). Each switch wakes the control long-polls. `fleet_stop` and
//! `fleet_start` are in `stops`.

use std::time::Duration;

use daffy_core::children::ChildPath;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::definitions::DefError;
use daffy_core::fleet::supervision::{self as sup, OperatorOp};
use daffy_core::fleet::{Actor, AgentName, FleetDb, FleetEvent, Query};
use daffy_core::{Seq, Timestamp};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::stops::{self, sup_body};
use super::{Sup, watch};
use crate::fleet::error_body;
use crate::{Parts, blocking};

/// The most rows one `fleet_log` or `fleet_alerts` answers.
const LIMIT: u32 = 1000;

pub(super) fn parts(parts: Parts, s: &Sup) -> Parts {
    let op = |f: fn(&Sup, Value) -> Result<Value, ErrorBody>| {
        let s = s.clone();
        move |v: Value| {
            let s = s.clone();
            async move { blocking(move || f(&s, v)).await }
        }
    };
    parts
        .op("fleet_status", op(status))
        .op("fleet_children", op(children))
        .op("fleet_kill", op(kill))
        .op("fleet_unkill", op(unkill))
        .op("fleet_hold", op(hold))
        .op("fleet_release", op(release))
        .op("fleet_command", op(command))
        .op("fleet_alerts", op(alerts))
        .op("fleet_ack", op(ack))
        .op("fleet_log", op(log))
        .op("fleet_stop", {
            let s = s.clone();
            move |v| stops::stop_op(s.clone(), v)
        })
        .op("fleet_start", {
            let s = s.clone();
            move |v| stops::start_op(s.clone(), v)
        })
}

pub(super) fn args<T: DeserializeOwned>(v: Value) -> Result<T, ErrorBody> {
    serde_json::from_value(v).map_err(|e| {
        ErrorBody::new(
            "invalid",
            format!("bad request: {e}"),
            Some("see 'daffy fleet --help'".into()),
        )
    })
}

pub(super) fn agent(name: &str) -> Result<AgentName, ErrorBody> {
    AgentName::parse(name).map_err(|e| {
        ErrorBody::new(
            "invalid",
            e.to_string(),
            Some("give the agent's name, for example pm".into()),
        )
    })
}

pub(super) fn def_body(e: &DefError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint())
}

pub(super) fn reason_or(r: Option<String>, default: &str) -> String {
    r.filter(|r| !r.trim().is_empty()).unwrap_or_else(|| default.to_owned())
}

#[derive(Deserialize)]
struct One {
    agent: Option<String>,
}

/// `{kill_switch, fleet_budget, alert_cursor, agents: [view]}`, one agent's
/// view, or one child's: `agent` may be a child path. `alert_cursor` is the
/// pusher's cursor and its lag (`alerts::Cursor`, daffy-21a89e).
pub(super) fn status(s: &Sup, v: Value) -> Result<Value, ErrorBody> {
    let One { agent: one } = args(v)?;
    let db = s.fleet.reader().map_err(|e| error_body(&e))?;
    if let Some(path) = one.as_deref().filter(|p| p.contains('/')) {
        return child(s, &db, path);
    }
    if let Some(name) = one {
        let name = agent(&name)?;
        if !daffy_core::fleet::definitions::is_agent(db.db(), &name).map_err(|e| def_body(&e))? {
            return Err(def_body(&DefError::NoAgent { agent: name.into() }));
        }
        return Ok(json!(watch::view(s, &db, &name).0));
    }
    let names = sup::agents(db.db()).map_err(|e| error_body(&e))?;
    let views: Vec<watch::View> = names
        .iter()
        .filter_map(|n| AgentName::parse(n).ok())
        .map(|n| watch::view(s, &db, &n).0)
        .collect();
    let kill = sup::kill_switch(db.db()).map_err(|e| error_body(&e))?;
    let budget =
        daffy_core::proxy::calls::fleet_budget(db.db()).map_err(|e| error_body(&e.into()))?;
    let cursor = sup::alerts::cursor(db.db()).map_err(|e| error_body(&e))?;
    Ok(json!({
        "kill_switch": kill,
        "fleet_budget": budget,
        "alert_cursor": cursor,
        "agents": views,
    }))
}

/// One child's view (`fleetd/supervision.md`, "Child status"): its row
/// of `fleet_children` and its `usage` over 24 h, its descendants'
/// included, as an agent's.
fn child(s: &Sup, db: &FleetDb, path: &str) -> Result<Value, ErrorBody> {
    let path = ChildPath::parse(path).map_err(|e| ErrorBody::new(e.code(), e.to_string(), None))?;
    let root = path.root();
    if !daffy_core::fleet::definitions::is_agent(db.db(), root).map_err(|e| def_body(&e))? {
        return Err(def_body(&DefError::NoAgent { agent: root.into() }));
    }
    let rows = sup::children::list(s.fleet.data(), db.db(), root, None)
        .map_err(|e| error_body(&e.into()))?;
    let row = rows.into_iter().find(|c| c.path == path).ok_or_else(|| {
        ErrorBody::new(
            "not_found",
            format!("{root} has no child {path}"),
            Some(format!("see 'daffy fleet children {root}'")),
        )
    })?;
    let now = s.fleet.clock().now();
    let usage = sup::status::usage(db.db(), &path.to_string(), now).unwrap_or_default();
    let mut v = json!(row);
    v["usage"] = watch::usage_value(&usage);
    Ok(v)
}

#[derive(Deserialize)]
struct Parent {
    agent: String,
}

/// `fleet_children {agent}` → `{agent, children}`: each child of the
/// agent at every depth (`fleetd/supervision.md`, "Child status").
pub(super) fn children(s: &Sup, v: Value) -> Result<Value, ErrorBody> {
    let Parent { agent: name } = args(v)?;
    let name = agent(&name)?;
    let db = s.fleet.reader().map_err(|e| error_body(&e))?;
    if !daffy_core::fleet::definitions::is_agent(db.db(), &name).map_err(|e| def_body(&e))? {
        return Err(def_body(&DefError::NoAgent { agent: name.into() }));
    }
    let children = sup::children::list(s.fleet.data(), db.db(), &name, None)
        .map_err(|e| error_body(&e.into()))?;
    Ok(json!({ "agent": name, "children": children }))
}

#[derive(Deserialize)]
struct Reason {
    #[serde(default)]
    reason: Option<String>,
}

fn kill(s: &Sup, v: Value) -> Result<Value, ErrorBody> {
    let Reason { reason } = args(v)?;
    let reason = reason.filter(|r| !r.trim().is_empty()).ok_or_else(|| {
        ErrorBody::new(
            "invalid",
            "the kill switch needs a reason",
            Some("give --reason <text>".into()),
        )
    })?;
    let changed =
        s.fleet.write(|db| sup::kill(db, &Actor::Operator, &reason)).map_err(|e| error_body(&e))?;
    s.queued.notify_waiters();
    Ok(json!({ "kill_switch": true, "changed": changed }))
}

fn unkill(s: &Sup, v: Value) -> Result<Value, ErrorBody> {
    let Reason { reason } = args(v)?;
    let reason = reason_or(reason, "cleared by the operator");
    let changed = s
        .fleet
        .write(|db| sup::unkill(db, &Actor::Operator, &reason))
        .map_err(|e| error_body(&e))?;
    s.queued.notify_waiters();
    Ok(json!({ "kill_switch": false, "changed": changed }))
}

#[derive(Deserialize)]
struct Hold {
    agent: String,
    #[serde(default)]
    reason: Option<String>,
}

fn hold(s: &Sup, v: Value) -> Result<Value, ErrorBody> {
    let Hold { agent: name, reason } = args(v)?;
    let name = agent(&name)?;
    let reason = reason.filter(|r| !r.trim().is_empty()).ok_or_else(|| {
        ErrorBody::new("invalid", "a hold needs a reason", Some("give --reason <text>".into()))
    })?;
    let changed = s
        .fleet
        .write(|db| Ok(sup::hold(db, &name, &Actor::Operator, &reason)))
        .map_err(|e| error_body(&e))?;
    let changed = changed.map_err(|e| def_body(&e))?;
    s.queued.notify_waiters();
    Ok(json!({ "agent": name, "held": true, "changed": changed }))
}

fn release(s: &Sup, v: Value) -> Result<Value, ErrorBody> {
    let Hold { agent: name, reason } = args(v)?;
    let name = agent(&name)?;
    let reason = reason_or(reason, "released by the operator");
    let changed = s
        .fleet
        .write(|db| Ok(sup::release(db, &name, &Actor::Operator, &reason)))
        .map_err(|e| error_body(&e))?;
    let changed = changed.map_err(|e| def_body(&e))?;
    s.queued.notify_waiters();
    Ok(json!({ "agent": name, "held": false, "changed": changed }))
}

#[derive(Deserialize)]
struct CommandArgs {
    agent: String,
    command: String,
    #[serde(default)]
    reason: Option<String>,
}

/// `fleet_command {agent, command, reason}` → `{agent, op, id}`: the
/// operator's `pause`, `resume` or `compact` of an agent, or of a running
/// subagent by its path (`fleetd/supervision.md`, "Commands to agentd",
/// daffy-acac).
fn command(s: &Sup, v: Value) -> Result<Value, ErrorBody> {
    let CommandArgs { agent: target, command: op, reason } = args(v)?;
    let path = ChildPath::parse(&target).map_err(|e| {
        let hint = "give an agent or a subagent's path, for example pm/verifier".to_owned();
        ErrorBody::new(e.code(), e.to_string(), Some(hint))
    })?;
    let op = OperatorOp::parse(&op).ok_or_else(|| {
        let hint = "give pause, resume or compact".to_owned();
        ErrorBody::new("invalid", format!("no command {op}"), Some(hint))
    })?;
    let (data, reason) = (s.fleet.data().to_owned(), reason.unwrap_or_default());
    let queued = s
        .fleet
        .write(|db| Ok(sup::command_to(db, &data, &path, op, &Actor::Operator, &reason)))
        .map_err(|e| error_body(&e))?;
    let id = queued.map_err(|e| sup_body(&e))?;
    s.queued.notify_waiters();
    Ok(json!({ "agent": path, "op": op.as_str(), "id": id }))
}

/// A `fleet_events` row with its payload as JSON.
fn row(e: FleetEvent) -> Value {
    let payload: Value = serde_json::from_str(&e.payload).unwrap_or(Value::String(e.payload));
    json!({
        "seq": e.seq, "ts": e.ts, "kind": e.kind, "v": e.v,
        "actor": e.actor, "agent": e.agent, "payload": payload,
    })
}

#[derive(Deserialize)]
struct AlertArgs {
    /// Rows of the last `since` ms; default 24 h.
    #[serde(default)]
    since_ms: Option<u64>,
    /// Only the open alerts, of any age.
    #[serde(default)]
    open: bool,
}

/// `{alerts: [{seq, ts, kind, actor, agent, code, text, agent_seq,
/// delivery, acked}]}`, oldest first (`sup::listing`): `kind` is `alert`
/// or `proc_push` (a run's push: `agent` `proc:<name>`, `code` its
/// status, `text` its body, and `procedure`, `run`, `title`);
/// `delivery` is `{state, at, tries, error}`, `acked` is `{at, by,
/// note}` or null (open; always null for a push). `open`: only the open
/// alerts.
fn alerts(s: &Sup, v: Value) -> Result<Value, ErrorBody> {
    let AlertArgs { since_ms, open } = args(v)?;
    let db = s.fleet.reader().map_err(|e| error_body(&e))?;
    let since = (!open).then(|| {
        let back = since_ms.map_or(Duration::from_hours(24), Duration::from_millis);
        let now = s.fleet.clock().now();
        Timestamp(now.as_millis() - i64::try_from(back.as_millis()).unwrap_or(i64::MAX))
    });
    let which = sup::listing::Which { since, open, limit: LIMIT };
    let rows = sup::listing::rows(db.db(), which).map_err(|e| error_body(&e))?;
    let alerts: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let mut v = json!({
                "seq": r.seq, "ts": r.ts, "kind": r.kind(), "actor": r.actor, "agent": r.agent,
                "code": r.code, "text": r.text, "agent_seq": r.agent_seq,
                "delivery": r.delivery, "acked": r.acked,
            });
            if let Some(p) = r.push {
                v["procedure"] = json!(p.procedure);
                v["run"] = json!(p.run.0);
                v["title"] = json!(p.title);
            }
            v
        })
        .collect();
    Ok(json!({ "alerts": alerts }))
}

#[derive(Deserialize)]
struct AckArgs {
    seqs: Vec<u64>,
    #[serde(default)]
    note: String,
}

/// `fleet_ack {seqs, note}` → `{acked: [seq], changed}`: the alerts it
/// acknowledged now; one acked already is left as it is.
fn ack(s: &Sup, v: Value) -> Result<Value, ErrorBody> {
    let AckArgs { seqs, note } = args(v)?;
    if seqs.is_empty() {
        return Err(ErrorBody::new(
            "invalid",
            "give the seq of at least one alert",
            Some("run 'daffy fleet alerts --open' for the open alerts".into()),
        ));
    }
    let seqs: Vec<Seq> = seqs.into_iter().map(Seq).collect();
    let done = s
        .fleet
        .write(|db| Ok(sup::acks::ack(db, &seqs, &Actor::Operator, &note)))
        .map_err(|e| error_body(&e))?;
    let acked = done.map_err(|e| sup_body(&e))?;
    Ok(json!({ "changed": !acked.is_empty(), "acked": acked }))
}

#[derive(Deserialize)]
struct LogArgs {
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    after: u64,
}

/// `{events}`: `fleet_events` after `after`, of one agent or all.
fn log(s: &Sup, v: Value) -> Result<Value, ErrorBody> {
    let LogArgs { agent: name, after } = args(v)?;
    let name = name.as_deref().map(agent).transpose()?;
    let db = s.fleet.reader().map_err(|e| error_body(&e))?;
    let q = Query {
        after: Seq(after),
        agent: name.as_ref().map(AgentName::as_str),
        limit: LIMIT,
        ..Query::default()
    };
    let rows = db.find(&q).map_err(|e| error_body(&e))?;
    Ok(json!({ "events": rows.into_iter().map(row).collect::<Vec<_>>() }))
}
