//! The operator's reads and changes of the gateway (`fleetd/gateway.md`,
//! "Commands"): what `daffy tools` and the dashboard's Tools pages run. Each
//! name is checked here, so every front end refuses alike: a
//! [`GatewayError`] with a stable code, the names that exist and a hint.
//!
//! - Backends: [`backends`] and [`remove`]. A removed backend keeps its
//!   row with `removed_at` (`tool_catalog` references it) and its tools
//!   get `gone_at`, so their calls answer `gone`. Adding the name again
//!   (fleetd's `backends::add`) brings the row back.
//! - The catalog: [`tools`], with an agent's status of each tool;
//!   [`catalog`], with each tool's input schema and the agents that have
//!   it granted (the dashboard's Tools page).
//! - Grants: [`grants`], [`grant`], [`revoke`]. A pattern must name a
//!   backend (`<backend>.*`) or a catalog tool.
//! - Calls: [`calls`], an agent's last `gateway_calls` rows.
//!
//! Each change is one transaction ([`transaction`]): a refusal rolls back,
//! so nothing of a refused change is kept.

use std::fmt::Write as _;

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

use super::backends::Auth;
use super::catalog::{self, fts_query};
use super::{ToolBackendRemoved, grants as rows};
use crate::Timestamp;
use crate::children::{ChildPath, Kind};
use crate::codemode::grants::{GrantStatus, Pattern};
use crate::fleet::{Actor, FleetDb, FleetError, FleetTx, supervision};
use crate::procedure::attribution::is_run_name;

/// The most names an error lists.
const SHOWN: usize = 20;

/// The most rows one [`calls`] answers.
pub const CALLS_MAX: u32 = 1000;

/// Why an operator's read or change of the gateway was refused. Each has a
/// stable [`code`](GatewayError::code) and a [`hint`](GatewayError::hint).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GatewayError {
    #[error("no agent {agent}. Agents: {}.", names(agents))]
    NoAgent { agent: String, agents: Vec<String> },
    /// `proc:<name>` of a procedure that is not in `procedures` (or is deleted).
    #[error("no procedure {name}. Procedures: {}.", names(procedures))]
    NoProcedure { name: String, procedures: Vec<String> },
    #[error("no tool backend {name}. Backends: {}.", names(backends))]
    NoBackend { name: String, backends: Vec<String> },
    #[error("no tool {tool} in the catalog. Tools of {backend}: {}.", names(tools))]
    NoTool { tool: String, backend: String, tools: Vec<String> },
    /// A bad pattern or reason.
    #[error("{message}")]
    Invalid { message: String, hint: String },
    /// A change to fleetd's own backend `fleet` (`fleetd/fleet-tools.md`).
    #[error("fleet is built in: {what}")]
    Builtin { what: &'static str },
    #[error(transparent)]
    Fleet(#[from] FleetError),
}

impl From<rusqlite::Error> for GatewayError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Fleet(e.into())
    }
}

impl GatewayError {
    /// Stable machine-readable code. Never rename one.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoAgent { .. }
            | Self::NoProcedure { .. }
            | Self::NoBackend { .. }
            | Self::NoTool { .. } => "not_found",
            Self::Invalid { .. } => "invalid",
            Self::Builtin { .. } => "conflict",
            Self::Fleet(e) => e.code(),
        }
    }

    /// What the operator can do about it.
    #[must_use]
    pub fn hint(&self) -> Option<String> {
        Some(match self {
            Self::NoAgent { agent, .. } => format!("add it with 'daffy def add {agent} <file>'"),
            Self::NoProcedure { name, .. } => format!("add it with 'daffy proc add {name} <file>'"),
            Self::NoBackend { .. } => "add one with 'daffy tools backend add <name> <url>'".into(),
            Self::NoTool { backend, .. } => {
                format!(
                    "'daffy tools list' lists the catalog; 'daffy tools refresh {backend}' updates it"
                )
            }
            Self::Invalid { hint, .. } => hint.clone(),
            Self::Builtin { .. } => {
                "revoke its grants instead: daffy tools revoke <agent> 'fleet.*'".into()
            }
            Self::Fleet(e) => return e.hint().map(str::to_owned),
        })
    }
}

/// `a, b, c`, at most [`SHOWN`] of them; `none` for no name.
fn names(all: &[String]) -> String {
    if all.is_empty() {
        return "none".into();
    }
    let mut out = all.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
    if all.len() > SHOWN {
        let _ = write!(out, " and {} more", all.len() - SHOWN);
    }
    out
}

/// A count or id SQLite holds as an `i64`.
fn unsigned(n: i64) -> u64 {
    u64::try_from(n).unwrap_or_default()
}

fn invalid(message: String, hint: &str) -> GatewayError {
    GatewayError::Invalid { message, hint: hint.into() }
}

type Result<T, E = GatewayError> = std::result::Result<T, E>;

/// Runs `f` in one transaction of `db`. A refusal rolls it back, like a
/// failure.
///
/// # Errors
///
/// The error of `f`; SQLite failures.
pub fn transaction<T>(
    db: &mut FleetDb,
    f: impl FnOnce(&mut FleetTx<'_>) -> Result<T>,
) -> Result<T> {
    let mut refused = None;
    let done = db.transaction(|tx| {
        f(tx).map_err(|e| match e {
            GatewayError::Fleet(e) => e,
            e => {
                let detail = e.to_string();
                refused = Some(e);
                FleetError::Storage { detail }
            }
        })
    });
    refused.map_or_else(|| done.map_err(Into::into), Err)
}

/// One backend as `daffy tools backends` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackendView {
    pub name: String,
    pub url: String,
    /// How fleetd reaches it.
    pub auth: Auth,
    /// Catalog tools with no `gone_at`.
    pub tools: u64,
    pub added_at: Timestamp,
    pub added_by: String,
    /// The last good `tools/list`.
    pub refreshed_at: Option<Timestamp>,
    /// The last refresh's error, if it failed.
    pub error: Option<String>,
}

/// Every backend, by name. A removed backend is none.
///
/// # Errors
///
/// SQLite failures.
pub fn backends(db: &Connection) -> Result<Vec<BackendView>> {
    let mut stmt = db.prepare_cached(
        "SELECT b.name, b.url, b.added_at, b.added_by, b.refreshed_at, b.error,
           (SELECT count(*) FROM tool_catalog c WHERE c.backend = b.name AND c.gone_at IS NULL),
           b.auth
         FROM tool_backends b WHERE b.removed_at IS NULL ORDER BY b.name",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(BackendView {
            name: r.get(0)?,
            url: r.get(1)?,
            auth: Auth::column(r, 7)?,
            added_at: Timestamp(r.get(2)?),
            added_by: r.get(3)?,
            refreshed_at: r.get::<_, Option<i64>>(4)?.map(Timestamp),
            error: r.get(5)?,
            tools: unsigned(r.get(6)?),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn no_backend(db: &Connection, name: &str) -> Result<GatewayError> {
    Ok(GatewayError::NoBackend { name: name.into(), backends: catalog::backends(db)? })
}

/// Removes backend `name` by `actor`, with its `tool_backend_removed` row:
/// each of its tools with no `gone_at` gets one, so its calls answer
/// `gone`. Grants stay. The number of tools that went.
///
/// # Errors
///
/// [`GatewayError::NoBackend`]; SQLite failures.
pub fn remove(db: &mut FleetDb, name: &str, actor: &Actor) -> Result<u64> {
    if name == super::builtin::NAME {
        return Err(GatewayError::Builtin { what: "it cannot be removed" });
    }
    transaction(db, |tx| {
        if catalog::url(tx.db(), name)?.is_none() {
            return Err(no_backend(tx.db(), name)?);
        }
        let now = tx.now().as_millis();
        let gone = tx.db().execute(
            "UPDATE tool_catalog SET gone_at = ?2 WHERE backend = ?1 AND gone_at IS NULL",
            params![name, now],
        )? as u64;
        tx.db().execute(
            "UPDATE tool_backends SET removed_at = ?2, removed_by = ?3 WHERE name = ?1",
            params![name, now, actor.to_string()],
        )?;
        tx.append(actor, None, &ToolBackendRemoved { name: name.into(), gone })?;
        Ok(gone)
    })
}

/// One catalog tool as `daffy tools list` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolView {
    /// `<backend>.<name>`.
    pub tool: String,
    pub backend: String,
    pub description: String,
    /// MCP's `readOnlyHint` at the last refresh that listed it.
    pub read_only: bool,
    pub gone_at: Option<Timestamp>,
    /// The agent's status of the tool as `search_tools` shows it, when an
    /// agent was asked about.
    pub status: Option<String>,
}

/// The whole catalog, gone tools too: by name, or with a `query` (any
/// word) in BM25 order. With `agent`, each tool's status for it.
///
/// # Errors
///
/// [`GatewayError::NoAgent`]; SQLite failures.
pub fn tools(db: &Connection, query: &str, agent: Option<&str>) -> Result<Vec<ToolView>> {
    let grants = match agent {
        Some(a) => {
            known_agent(db, a)?;
            Some(rows::lineage_rows(db, a)?)
        }
        None => None,
    };
    let fts = fts_query(query);
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<ToolView> {
        Ok(ToolView {
            tool: r.get(0)?,
            backend: r.get(1)?,
            description: r.get(2)?,
            read_only: r.get(4)?,
            gone_at: r.get::<_, Option<i64>>(3)?.map(Timestamp),
            status: None,
        })
    };
    let mut views: Vec<ToolView> = if fts.is_empty() {
        let mut stmt = db.prepare_cached(
            "SELECT tool, backend, description, gone_at, read_only FROM tool_catalog
             ORDER BY tool",
        )?;
        stmt.query_map([], map)?.collect::<rusqlite::Result<_>>()?
    } else {
        let mut stmt = db.prepare_cached(
            "SELECT c.tool, c.backend, c.description, c.gone_at, c.read_only
             FROM tool_catalog_fts JOIN tool_catalog c ON c.rowid = tool_catalog_fts.rowid
             WHERE tool_catalog_fts MATCH ?1 ORDER BY bm25(tool_catalog_fts), c.tool",
        )?;
        stmt.query_map([fts], map)?.collect::<rusqlite::Result<_>>()?
    };
    if let Some(lineage) = grants {
        for v in &mut views {
            let (who, status) = rows::status_for(&lineage, &v.tool);
            v.status = Some(status.text(who, &v.tool));
        }
    }
    Ok(views)
}

/// One catalog tool on the dashboard's Tools page.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogTool {
    /// As [`tools`] shows it, with no agent's status.
    pub view: ToolView,
    /// The input schema the backend listed.
    pub input_schema: Value,
    /// The agents whose status of the tool is `granted`, by name.
    pub granted: Vec<String>,
}

/// [`tools`] with no agent, each tool with its input schema and the
/// agents that have it granted.
///
/// # Errors
///
/// SQLite failures.
pub fn catalog(db: &Connection, query: &str) -> Result<Vec<CatalogTool>> {
    let views = tools(db, query, None)?;
    let mut stmt = db.prepare_cached("SELECT tool, input_schema FROM tool_catalog")?;
    let mut schemas: HashMap<String, String> =
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut agents = Vec::new();
    for agent in supervision::agents(db)? {
        let grants = rows::lineage_rows(db, &agent)?;
        agents.push((agent, grants));
    }
    Ok(views
        .into_iter()
        .map(|view| {
            let schema = schemas.remove(&view.tool).unwrap_or_default();
            let granted = agents
                .iter()
                .filter(|(_, g)| rows::status_for(g, &view.tool).1 == GrantStatus::Granted)
                .map(|(a, _)| a.clone())
                .collect();
            CatalogTool {
                input_schema: serde_json::from_str(&schema).unwrap_or(Value::String(schema)),
                granted,
                view,
            }
        })
        .collect())
}

/// `agent` is in `agents`, or is a subagent whose root is: a child has its
/// root's grants before its definition is added (A9). `proc:<name>` is a
/// procedure's grantee (K8): `name` is a procedure not deleted.
fn known_agent(db: &Connection, agent: &str) -> Result<()> {
    if let Some(name) = agent.strip_prefix(rows::PROC) {
        return known_procedure(db, name);
    }
    let subagent = ChildPath::parse(agent).is_ok_and(|p| p.kind() == Kind::Subagent);
    let name = if subagent { rows::grantee(agent) } else { agent };
    let found: Option<i64> =
        db.query_row("SELECT 1 FROM agents WHERE name = ?1", [name], |r| r.get(0)).optional()?;
    match found {
        Some(_) => Ok(()),
        None => {
            Err(GatewayError::NoAgent { agent: agent.into(), agents: supervision::agents(db)? })
        }
    }
}

/// `name` is in `procedures` and not deleted. A fleet.db without the
/// procedures feature's table has none.
fn known_procedure(db: &Connection, name: &str) -> Result<()> {
    let table: Option<i64> = db
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'procedures'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let mut procedures = Vec::new();
    if table.is_some() {
        let mut stmt = db
            .prepare_cached("SELECT name FROM procedures WHERE deleted_at IS NULL ORDER BY name")?;
        procedures = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    }
    if procedures.iter().any(|p| p == name) {
        return Ok(());
    }
    Err(GatewayError::NoProcedure { name: name.into(), procedures })
}

/// One `tool_grants` row. A revoke of one tool under `<backend>.*` has
/// only `revoked_*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GrantView {
    pub pattern: String,
    pub granted_at: Option<Timestamp>,
    pub granted_by: Option<String>,
    pub revoked_at: Option<Timestamp>,
    pub revoked_by: Option<String>,
    pub reason: Option<String>,
    /// The ancestor whose row a child inherits (A9); `None` for a row of
    /// the agent's own.
    pub from: Option<String>,
}

/// Every grant row of `agent`, by pattern; for a subagent also the rows it
/// inherits, each with `from`, except a pattern a nearer row has.
///
/// # Errors
///
/// [`GatewayError::NoAgent`]; SQLite failures.
pub fn grants(db: &Connection, agent: &str) -> Result<Vec<GrantView>> {
    known_agent(db, agent)?;
    let mut out: Vec<GrantView> = Vec::new();
    for (who, own) in rows::lineage_rows(db, agent)? {
        let from = (who != agent).then_some(who);
        for r in own {
            if out.iter().any(|v| v.pattern == r.pattern.as_str()) {
                continue;
            }
            let (granted_at, granted_by) =
                r.granted.map_or((None, None), |(at, by)| (Some(at), Some(by)));
            out.push(GrantView {
                pattern: r.pattern.to_string(),
                granted_at,
                granted_by,
                revoked_at: r.revoked.as_ref().map(|v| v.at),
                revoked_by: r.revoked.as_ref().map(|v| v.by.clone()),
                reason: r.revoked.map(|v| v.reason),
                from: from.clone(),
            });
        }
    }
    out.sort_by(|a, b| a.pattern.cmp(&b.pattern));
    Ok(out)
}

/// `pattern` as a [`Pattern`] that names a backend (`<backend>.*`) or a
/// catalog tool. A removed backend counts only with `removed_ok`, so a
/// grant names what is there and a revoke what was.
fn known_pattern(db: &Connection, pattern: &str, removed_ok: bool) -> Result<Pattern> {
    let p = Pattern::parse(pattern)
        .map_err(|e| invalid(e.to_string(), "for example github.create_issue or github.*"))?;
    let backend = p.backend();
    let row: Option<Option<i64>> = db
        .query_row("SELECT removed_at FROM tool_backends WHERE name = ?1", [backend], |r| r.get(0))
        .optional()?;
    if !row.is_some_and(|removed| removed.is_none() || removed_ok) {
        return Err(no_backend(db, backend)?);
    }
    if p.is_backend_wide() {
        return Ok(p);
    }
    let found: Option<i64> = db
        .query_row("SELECT 1 FROM tool_catalog WHERE tool = ?1", [p.as_str()], |r| r.get(0))
        .optional()?;
    if found.is_none() {
        let mut stmt = db.prepare_cached(
            "SELECT tool FROM tool_catalog WHERE backend = ?1 AND gone_at IS NULL ORDER BY tool",
        )?;
        let tools = stmt.query_map([backend], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        return Err(GatewayError::NoTool { tool: p.to_string(), backend: backend.into(), tools });
    }
    Ok(p)
}

/// Grants `pattern` to `agent` by `actor` ([`rows::grant`]). `false`
/// when it was granted already.
///
/// # Errors
///
/// [`GatewayError::NoAgent`], `Invalid` (not a pattern), `NoBackend`,
/// `NoTool`; SQLite failures.
pub fn grant(db: &mut FleetDb, agent: &str, pattern: &str, actor: &Actor) -> Result<bool> {
    transaction(db, |tx| {
        known_agent(tx.db(), agent)?;
        let p = known_pattern(tx.db(), pattern, false)?;
        Ok(rows::grant(tx, agent, &p, actor)?)
    })
}

/// Revokes `pattern` of `agent` by `actor` with `reason`
/// ([`rows::revoke`]). `false` when it was not granted.
///
/// # Errors
///
/// As [`grant`], and `Invalid` for an empty reason.
pub fn revoke(
    db: &mut FleetDb,
    agent: &str,
    pattern: &str,
    actor: &Actor,
    reason: &str,
) -> Result<bool> {
    if reason.trim().is_empty() {
        return Err(invalid("a revoke needs a reason".into(), "give --reason <text>"));
    }
    transaction(db, |tx| {
        known_agent(tx.db(), agent)?;
        let p = known_pattern(tx.db(), pattern, true)?;
        Ok(rows::revoke(tx, agent, &p, actor, reason)?)
    })
}

/// One `gateway_calls` row, without its result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallView {
    /// `<agent>/<epoch>/<step_id>/<n>`.
    pub key: String,
    pub step_id: u64,
    pub n: u32,
    pub tool: String,
    pub started_at: Timestamp,
    /// `sent`, `done` or `unknown`.
    pub state: String,
    /// `core/codemode.md`, "Call results"; none while `sent`.
    pub outcome: Option<String>,
    pub duration_ms: Option<u64>,
}

/// The last `limit` calls of `agent`, an agent's or any child's path, or
/// a procedure run's (at most [`CALLS_MAX`]), oldest first.
///
/// # Errors
///
/// [`GatewayError::NoAgent`]; SQLite failures.
pub fn calls(db: &Connection, agent: &str, limit: u32) -> Result<Vec<CallView>> {
    // Any child's path: a subsession's calls are its own rows too. A
    // procedure run's paths (`run-<id>`, its calls) name no agent.
    let root = rows::grantee(agent);
    if !is_run_name(root) {
        known_agent(db, root)?;
    }
    let mut stmt = db.prepare_cached(
        "SELECT key, step_id, n, tool, started_at, state, outcome, duration_ms
         FROM gateway_calls WHERE agent = ?1 ORDER BY started_at DESC, rowid DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![agent, limit.min(CALLS_MAX)], |r| {
        Ok(CallView {
            key: r.get(0)?,
            step_id: unsigned(r.get(1)?),
            n: r.get(2)?,
            tool: r.get(3)?,
            started_at: Timestamp(r.get(4)?),
            state: r.get(5)?,
            outcome: r.get(6)?,
            duration_ms: r.get::<_, Option<i64>>(7)?.map(unsigned),
        })
    })?;
    let mut out: Vec<CallView> = rows.collect::<rusqlite::Result<_>>()?;
    out.reverse();
    Ok(out)
}
