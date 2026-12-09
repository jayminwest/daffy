//! The operator's ops behind `daffy tools` (`fleetd/gateway.md`,
//! "Commands"), each by `operator`. The checks, the rows and the refusals
//! are `gateway::admin`'s; this module parses each request and answers its
//! JSON. `backend add`, `backend set` and `refresh` are `super::backends`', also the
//! dashboard's way in; `backend rm` is [`admin::remove`].

use daffy_core::control::ErrorBody;
use daffy_core::fleet::gateway::admin::{self, GatewayError};
use daffy_core::fleet::gateway::backends::Auth;
use daffy_core::fleet::gateway::catalog::Counts;
use daffy_core::fleet::{Actor, FleetDb};
use rusqlite::Connection;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::backends;
use crate::fleet::error_body;
use crate::{Fleet, Parts, blocking};

/// The calls `tools_calls` answers when the request names no limit.
const CALLS: u32 = 20;

pub(super) fn parts(parts: Parts, fleet: &Fleet) -> Parts {
    let read = |f: fn(&Connection, Value) -> Result<Value, ErrorBody>| {
        let fleet = fleet.clone();
        move |v: Value| {
            let fleet = fleet.clone();
            async move { blocking(move || f(fleet.reader().map_err(|e| error_body(&e))?.db(), v)).await }
        }
    };
    let write = |f: fn(&mut FleetDb, Value) -> Result<Value, ErrorBody>| {
        let fleet = fleet.clone();
        move |v: Value| {
            let fleet = fleet.clone();
            async move {
                blocking(move || fleet.write(|db| Ok(f(db, v))).map_err(|e| error_body(&e))?).await
            }
        }
    };
    let (add_fleet, set_fleet, refresh_fleet) = (fleet.clone(), fleet.clone(), fleet.clone());
    parts
        .op("tools_backends", read(backend_list))
        .op("tools_backend_add", move |v| backend_add(add_fleet.clone(), v))
        .op("tools_backend_set", move |v| backend_set(set_fleet.clone(), v))
        .op("tools_backend_rm", write(backend_rm))
        .op("tools_refresh", move |v| refresh_op(refresh_fleet.clone(), v))
        .op("tools_list", read(list))
        .op("tools_grants", read(grants))
        .op("tools_grant", write(grant))
        .op("tools_revoke", write(revoke))
        .op("tools_calls", read(calls))
}

fn args<T: DeserializeOwned>(v: Value) -> Result<T, ErrorBody> {
    serde_json::from_value(v).map_err(|e| {
        ErrorBody::new(
            "invalid",
            format!("bad request: {e}"),
            Some("see 'daffy tools --help'".into()),
        )
    })
}

/// A refusal as the socket and the dashboard answer it.
#[must_use]
pub fn body(e: &GatewayError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint())
}

fn backend_list(db: &Connection, _: Value) -> Result<Value, ErrorBody> {
    let views = admin::backends(db).map_err(|e| body(&e))?;
    Ok(json!({ "backends": views }))
}

#[derive(Deserialize)]
struct Add {
    name: String,
    url: String,
}

/// `backend add`: `backends::add` checks, lists and adds in one go.
async fn backend_add(fleet: Fleet, v: Value) -> Result<Value, ErrorBody> {
    let Add { name, url } = args(v)?;
    let counts = backends::add(&fleet, &name, &url, Actor::Operator).await?;
    Ok(json!({ "name": name, "url": url, "tools": counts.tools }))
}

#[derive(Deserialize)]
struct Set {
    name: String,
    url: String,
    auth: Auth,
}

/// `backend set`: `backends::set` checks, lists and sets in one go.
async fn backend_set(fleet: Fleet, v: Value) -> Result<Value, ErrorBody> {
    let Set { name, url, auth } = args(v)?;
    let counts = backends::set(&fleet, &name, &url, auth, Actor::Operator).await?;
    Ok(json!({ "name": name, "url": url, "auth": auth, "tools": counts.tools }))
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

fn backend_rm(db: &mut FleetDb, v: Value) -> Result<Value, ErrorBody> {
    let Name { name } = args(v)?;
    let gone = admin::remove(db, &name, &Actor::Operator).map_err(|e| body(&e))?;
    Ok(json!({ "name": name, "gone": gone }))
}

#[derive(Deserialize)]
struct Refresh {
    #[serde(default)]
    backend: Option<String>,
}

/// One backend's refresh: `{name, tools, added, gone, error}`.
fn refreshed(name: &str, done: Result<Counts, ErrorBody>) -> Value {
    match done {
        Ok(c) => json!({
            "name": name, "tools": c.tools, "added": c.added, "gone": c.gone, "error": null,
        }),
        Err(e) => json!({
            "name": name, "tools": null, "added": null, "gone": null, "error": e.error,
        }),
    }
}

/// One named backend: its refresh, or its error. Every backend: each
/// one's refresh, a failed one with its `error`.
async fn refresh_op(fleet: Fleet, v: Value) -> Result<Value, ErrorBody> {
    let Refresh { backend } = args(v)?;
    if let Some(name) = backend {
        let counts = backends::refresh(&fleet, &name, Actor::Operator).await?;
        return Ok(json!({ "backends": [refreshed(&name, Ok(counts))] }));
    }
    let all = backends::refresh_all(&fleet, &Actor::Operator).await?;
    let rows: Vec<_> = all.into_iter().map(|(name, done)| refreshed(&name, done)).collect();
    Ok(json!({ "backends": rows }))
}

#[derive(Deserialize)]
struct List {
    #[serde(default)]
    query: String,
    #[serde(default)]
    agent: Option<String>,
}

fn list(db: &Connection, v: Value) -> Result<Value, ErrorBody> {
    let List { query, agent } = args(v)?;
    let tools = admin::tools(db, &query, agent.as_deref()).map_err(|e| body(&e))?;
    Ok(json!({ "tools": tools }))
}

#[derive(Deserialize)]
struct Agent {
    agent: String,
}

fn grants(db: &Connection, v: Value) -> Result<Value, ErrorBody> {
    let Agent { agent } = args(v)?;
    let grants = admin::grants(db, &agent).map_err(|e| body(&e))?;
    Ok(json!({ "agent": agent, "grants": grants }))
}

#[derive(Deserialize)]
struct Grant {
    agent: String,
    pattern: String,
    #[serde(default)]
    reason: String,
}

fn grant(db: &mut FleetDb, v: Value) -> Result<Value, ErrorBody> {
    let Grant { agent, pattern, .. } = args(v)?;
    let changed = admin::grant(db, &agent, &pattern, &Actor::Operator).map_err(|e| body(&e))?;
    Ok(json!({ "agent": agent, "pattern": pattern, "changed": changed }))
}

fn revoke(db: &mut FleetDb, v: Value) -> Result<Value, ErrorBody> {
    let Grant { agent, pattern, reason } = args(v)?;
    let changed =
        admin::revoke(db, &agent, &pattern, &Actor::Operator, &reason).map_err(|e| body(&e))?;
    Ok(json!({ "agent": agent, "pattern": pattern, "changed": changed }))
}

#[derive(Deserialize)]
struct Calls {
    agent: String,
    #[serde(default)]
    limit: Option<u32>,
}

fn calls(db: &Connection, v: Value) -> Result<Value, ErrorBody> {
    let Calls { agent, limit } = args(v)?;
    let calls = admin::calls(db, &agent, limit.unwrap_or(CALLS)).map_err(|e| body(&e))?;
    Ok(json!({ "agent": agent, "calls": calls }))
}
