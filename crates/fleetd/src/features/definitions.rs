//! Definitions (`fleetd/definitions.md`): the `agents` and
//! `definition_versions` tables, `GET /v1/definition` (the sync long-poll),
//! `PUT /v1/children/<name>/definition` (a subagent's definition, M7) and
//! the socket ops behind `daffy def`. The checks, the stamp and the rows
//! are `daffy_core::fleet::definitions`.
//!
//! A request's `x-daffy-agent` names whose definition it is: the VM's agent
//! or one of its subagents ([`attribution::path`]); any other path is 403
//! `wrong_agent`. Only the VM's agent saves a child's definition (A3).
//!
//! The dashboard's editor (`features::dashboard::definition`) is mounted
//! here: its saves wake the long-polls as `def_push` does.
//!
//! [`unknown`] is the `agents` check of other features' routes: a caller
//! that passed the header check but is not an agent gets 404 `not_found`.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use daffy_core::children::{ChildPath, Kind};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::definitions::{self as defs, DefError, Saved, Version, VersionMeta};
use daffy_core::fleet::{AgentName, FleetDb};
use daffy_core::replica;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::features::dashboard;
use crate::fleet::error_body;
use crate::http::{Caller, error};
use crate::{BINARY, Feature, Fleet, Parts, attribution, blocking, no_recover};

pub const FEATURE: Feature = Feature { schema: defs::SCHEMA, recover: no_recover, mount };

/// The longest `wait` of one sync request; a longer one is cut to this.
pub const MAX_WAIT: Duration = Duration::from_secs(300);

/// Who saves through the control socket: its one peer is the operator.
const OPERATOR: &str = "operator";

#[derive(Clone)]
struct Defs {
    fleet: Fleet,
    /// Notified after each save that adds a row: long-polls look again.
    saved: Arc<Notify>,
}

fn mount(fleet: &Fleet) -> Parts {
    let s = Defs { fleet: fleet.clone(), saved: Arc::default() };
    let routes = Router::new()
        .route("/definition", get(sync))
        .route("/children/{name}/definition", put(save_child))
        .with_state(s.clone());
    let op = |f: fn(&Defs, Value) -> Result<Value, ErrorBody>| {
        let s = s.clone();
        move |v: Value| {
            let s = s.clone();
            async move { blocking(move || f(&s, v)).await }
        }
    };
    Parts::new()
        .agent(routes)
        .dashboard(dashboard::definition::routes(fleet, s.saved.clone()))
        .op("def_add", op(add))
        .op("def_push", op(push))
        .op("def_revert", op(revert))
        .op("def_show", op(show))
        .op("def_log", op(log))
        .op("def_diff", op(diff))
}

/// The 404 `not_found` answer for a caller that is not in `agents`, or a
/// 500 on a DB failure; `None` for an agent. For other features' agent
/// routes.
pub async fn unknown(fleet: &Fleet, agent: &AgentName) -> Option<Response> {
    let (fleet, agent) = (fleet.clone(), agent.clone());
    let found = blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        defs::is_agent(db.db(), &agent).map(|known| (known, agent)).map_err(|e| body(&e))
    })
    .await;
    match found {
        Ok((true, _)) => None,
        Ok((false, agent)) => Some(refuse(&body(&DefError::NoAgent { agent: agent.into() }))),
        Err(e) => Some(refuse(&e)),
    }
}

fn body(e: &DefError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint())
}

fn refuse(e: &ErrorBody) -> Response {
    let status = match e.code.as_str() {
        "not_found" => StatusCode::NOT_FOUND,
        "invalid" => StatusCode::UNPROCESSABLE_ENTITY,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    error(status, e)
}

/// 403 `wrong_agent` with `text`.
fn wrong_agent(text: String) -> Response {
    let hint = "agentd sends the path of its own log; report this as a bug".to_owned();
    error(StatusCode::FORBIDDEN, &ErrorBody::new("wrong_agent", text, Some(hint)))
}

#[derive(Deserialize)]
struct SyncQuery {
    #[serde(default)]
    after: u64,
    /// Seconds.
    #[serde(default)]
    wait: u64,
}

/// `GET /v1/definition?after=<n>&wait=<seconds>`: 200 with the latest
/// version once it is newer than `after`, 204 after `wait` or when a stop
/// starts ([`Fleet::stopping`]), 404 for a VM
/// that is not an agent. The caller is the header's: no agent reads
/// another's definition. A subagent's agentd names itself with
/// `x-daffy-agent` and gets its own (M7).
async fn sync(
    State(s): State<Defs>,
    Caller(vm): Caller,
    headers: HeaderMap,
    Query(q): Query<SyncQuery>,
) -> Response {
    if let Some(refused) = unknown(&s.fleet, &vm).await {
        return refused;
    }
    let agent = match attribution::path(&vm, &headers) {
        Ok(p) if p.kind() == Kind::Subsession => {
            let text = format!("{p} is a subsession: it runs on its parent's definition");
            let hint = "a subsession does not sync a definition; report this as a bug".to_owned();
            return error(StatusCode::NOT_FOUND, &ErrorBody::new("not_found", text, Some(hint)));
        }
        Ok(p) => p,
        Err(text) => return wrong_agent(text),
    };
    let deadline = Instant::now() + Duration::from_secs(q.wait).min(MAX_WAIT);
    loop {
        // Listen before the read, so a save between the two is not missed.
        let saved = s.saved.notified();
        tokio::pin!(saved);
        saved.as_mut().enable();
        let (fleet, who) = (s.fleet.clone(), agent.clone());
        let newer = blocking(move || {
            let db = fleet.reader().map_err(|e| error_body(&e))?;
            defs::newer(db.db(), &who, q.after).map_err(|e| body(&e))
        })
        .await;
        match newer {
            Ok(Some(v)) => {
                let answer =
                    json!({ "version": v.meta.version, "sha256": v.meta.sha256, "text": v.text });
                return Json(answer).into_response();
            }
            Ok(None) => {}
            Err(e) => return refuse(&e),
        }
        if !s.fleet.wait(deadline, saved).await {
            return StatusCode::NO_CONTENT.into_response();
        }
    }
}

#[derive(Deserialize)]
struct ChildText {
    text: String,
}

/// `PUT /v1/children/<name>/definition {text}` from the parent's agentd
/// (`fleetd/definitions.md`, "Child definitions"): 200 `{version,
/// sha256}`, saved or equal to the latest; 422 with each field, the
/// child's value and the parent's, and no row. The parent is the VM's
/// agent: only an agent starts subagents.
async fn save_child(
    State(s): State<Defs>,
    Caller(vm): Caller,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(child): Json<ChildText>,
) -> Response {
    match attribution::path(&vm, &headers) {
        Ok(p) if p.kind() == Kind::Agent => {}
        Ok(p) => {
            return wrong_agent(format!(
                "x-daffy-agent is {p}: only the VM's agent {vm} saves a subagent's definition (A3)"
            ));
        }
        Err(text) => return wrong_agent(text),
    }
    let fleet = s.fleet.clone();
    let saved = blocking(move || {
        let saved = fleet.write(|db| Ok(defs::save_child(db, &vm, &name, &child.text)));
        saved.map_err(|e| error_body(&e))
    })
    .await;
    let failed = match saved {
        Ok(Ok(saved)) => {
            if saved.added {
                s.saved.notify_waiters();
            }
            let v = &saved.version.meta;
            return Json(json!({ "version": v.version, "sha256": v.sha256 })).into_response();
        }
        Ok(Err(e)) => e,
        Err(e) => return refuse(&e),
    };
    let mut answer = serde_json::to_value(body(&failed)).unwrap_or_default();
    if let DefError::Invalid { errors } = &failed {
        answer["errors"] = json!(errors);
    }
    let status = if failed.code() == "invalid" {
        StatusCode::UNPROCESSABLE_ENTITY
    } else if failed.code() == "not_found" {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    (status, Json(answer)).into_response()
}

fn args<T: DeserializeOwned>(v: Value) -> Result<T, ErrorBody> {
    serde_json::from_value(v).map_err(|e| {
        ErrorBody::new(
            "invalid",
            format!("bad request: {e}"),
            Some("see 'daffy def --help'".into()),
        )
    })
}

#[derive(Deserialize)]
struct Save {
    agent: ChildPath,
    text: String,
    #[serde(default)]
    comment: String,
}

#[derive(Deserialize)]
struct Revert {
    agent: ChildPath,
    version: u64,
    #[serde(default)]
    comment: String,
}

#[derive(Deserialize)]
struct Show {
    agent: ChildPath,
    version: Option<u64>,
}

#[derive(Deserialize)]
struct Agent {
    agent: ChildPath,
}

#[derive(Deserialize)]
struct Diff {
    agent: ChildPath,
    a: u64,
    b: u64,
}

fn meta(m: &VersionMeta) -> Value {
    let mut v = serde_json::to_value(m).unwrap_or_default();
    v["label"] = json!(m.label());
    v
}

fn full(v: &Version) -> Value {
    let mut out = meta(&v.meta);
    out["text"] = json!(v.text);
    out
}

/// Runs a save on the writer and wakes the long-polls when it added a row.
fn saving(
    s: &Defs,
    f: impl FnOnce(&mut FleetDb) -> Result<Saved, DefError>,
) -> Result<Value, ErrorBody> {
    let saved = s.fleet.write(|db| Ok(f(db))).map_err(|e| error_body(&e))?.map_err(|e| body(&e))?;
    if saved.added {
        s.saved.notify_waiters();
    }
    let mut out = meta(&saved.version.meta);
    out["added"] = json!(saved.added);
    Ok(out)
}

fn add(s: &Defs, v: Value) -> Result<Value, ErrorBody> {
    let a: Save = args(v)?;
    saving(s, |db| defs::add(db, &a.agent, &a.text, OPERATOR, &a.comment))
}

fn push(s: &Defs, v: Value) -> Result<Value, ErrorBody> {
    let a: Save = args(v)?;
    let out = saving(s, |db| defs::save(db, &a.agent, &a.text, OPERATOR, &a.comment))?;
    Ok(warned(s, &a.agent, out))
}

fn revert(s: &Defs, v: Value) -> Result<Value, ErrorBody> {
    let a: Revert = args(v)?;
    let out = saving(s, |db| defs::revert(db, &a.agent, a.version, &a.comment))?;
    Ok(warned(s, &a.agent, out))
}

/// A push or revert answer, with `warning` set when the agent last started
/// with a binary older than this fleetd (null otherwise, also when the
/// replica cannot say): a field that binary does not know would make the
/// saved text not valid there.
fn warned(s: &Defs, agent: &ChildPath, mut out: Value) -> Value {
    let name = agent.to_string();
    let file = replica::file(s.fleet.data(), &name);
    let running = replica::binary(&file).ok().flatten();
    let warning = running.and_then(|r| defs::older_binary(&name, &r, BINARY));
    out["warning"] = json!(warning);
    out
}

/// A read on a connection of its own.
fn read<T>(s: &Defs, f: impl FnOnce(&FleetDb) -> Result<T, DefError>) -> Result<T, ErrorBody> {
    let db = s.fleet.reader().map_err(|e| error_body(&e))?;
    f(&db).map_err(|e| body(&e))
}

fn show(s: &Defs, v: Value) -> Result<Value, ErrorBody> {
    let a: Show = args(v)?;
    let v = read(s, |db| match a.version {
        Some(n) => defs::get(db.db(), &a.agent, n),
        None => defs::latest(db.db(), &a.agent),
    })?;
    Ok(full(&v))
}

fn log(s: &Defs, v: Value) -> Result<Value, ErrorBody> {
    let a: Agent = args(v)?;
    let versions = read(s, |db| defs::list(db.db(), &a.agent))?;
    let latest = versions.last().map(|m| m.version);
    let file = replica::file(s.fleet.data(), &a.agent.to_string());
    let running = replica::running(&file).map_err(|e| {
        ErrorBody::new(
            e.code(),
            format!("cannot read the replica: {e}"),
            e.hint().map(str::to_owned),
        )
    })?;
    Ok(json!({
        "agent": a.agent,
        "versions": versions.iter().map(meta).collect::<Vec<_>>(),
        "latest": latest,
        "running": running,
    }))
}

fn diff(s: &Defs, v: Value) -> Result<Value, ErrorBody> {
    let a: Diff = args(v)?;
    let (old, new) =
        read(s, |db| Ok((defs::get(db.db(), &a.agent, a.a)?, defs::get(db.db(), &a.agent, a.b)?)))?;
    Ok(json!({
        "agent": a.agent,
        "a": meta(&old.meta),
        "b": meta(&new.meta),
        "fields": defs::changed_fields(&old.text, &new.text),
        "diff": defs::line_diff(&old.text, &new.text),
    }))
}
