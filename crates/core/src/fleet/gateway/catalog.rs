//! Backends and the tool catalog (`fleetd/gateway.md`, "Tables",
//! "Search", "Refresh"). A refresh's IO (MCP `tools/list`) is fleetd's;
//! [`refreshed`] writes what it listed.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

use super::backends::Auth;
use super::{ToolBackendAdded, ToolBackendSet, ToolCatalogRefreshed, grants};
use crate::Timestamp;
use crate::codemode::GrantStatus;
use crate::codemode::gateway::{Found, Hit, Search, render};
use crate::fleet::{Actor, FleetError, FleetTx, Result};

/// One tool of a backend's `tools/list`.
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    /// The MCP tool name; the catalog's tool is `<backend>.<name>`.
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    /// MCP's `annotations.readOnlyHint` is `true`: the tool only reads.
    pub read_only: bool,
}

/// What one refresh changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Counts {
    /// Tools the backend lists now.
    pub tools: u64,
    /// New tools, and tools back after a `gone_at`.
    pub added: u64,
    /// Tools that got a `gone_at`.
    pub gone: u64,
}

/// A catalog row, as checks 6 and the send read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub backend: String,
    /// The MCP tool name.
    pub name: String,
    /// The backend's URL.
    pub url: String,
    /// How fleetd reaches the backend.
    pub auth: Auth,
    pub gone_at: Option<Timestamp>,
    /// MCP's `readOnlyHint`: a read-only caller may call it.
    pub read_only: bool,
}

/// Adds backend `name` at `url` by `actor`, with its `tool_backend_added`
/// row, as an `integration` backend. A removed backend of that name comes
/// back with the new URL; its tools stay gone until a refresh lists them.
/// The caller checks the name and the URL first (fleetd's `backends::add`).
///
/// # Errors
///
/// SQLite failures, a name in use among them.
pub fn add_backend(tx: &mut FleetTx<'_>, name: &str, url: &str, actor: &Actor) -> Result<()> {
    let written = tx.db().execute(
        "INSERT INTO tool_backends (name, url, added_at, added_by) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(name) DO UPDATE SET url = excluded.url, added_at = excluded.added_at,
           added_by = excluded.added_by, refreshed_at = NULL, error = NULL,
           removed_at = NULL, removed_by = NULL, auth = 'integration'
         WHERE tool_backends.removed_at IS NOT NULL",
        params![name, url, tx.now().as_millis(), actor.to_string()],
    )?;
    if written == 0 {
        return Err(FleetError::Storage { detail: format!("tool backend {name} exists") });
    }
    let added = ToolBackendAdded { name: name.into(), url: url.into() };
    tx.append(actor, None, &added)?;
    Ok(())
}

/// Sets backend `name` to `url` and `auth` by `actor`, with its
/// `tool_backend_set` row (`daffy tools backend set`). Its name, catalog
/// and grants stay. The caller checks the URL for `auth` first (fleetd's
/// `backends::set`).
///
/// # Errors
///
/// SQLite failures; a backend not in `tool_backends`, or removed.
pub fn set_backend(
    tx: &mut FleetTx<'_>,
    name: &str,
    url: &str,
    auth: Auth,
    actor: &Actor,
) -> Result<()> {
    let written = tx.db().execute(
        "UPDATE tool_backends SET url = ?2, auth = ?3 WHERE name = ?1 AND removed_at IS NULL",
        params![name, url, auth.as_str()],
    )?;
    if written == 0 {
        return Err(FleetError::Storage { detail: format!("no tool backend {name}") });
    }
    let set = ToolBackendSet { name: name.into(), url: url.into(), auth };
    tx.append(actor, None, &set)?;
    Ok(())
}

/// The URL and [`Auth`] of backend `name`, if it exists (and is not
/// removed).
///
/// # Errors
///
/// SQLite failures; an `auth` this binary does not know.
pub fn endpoint(db: &Connection, name: &str) -> Result<Option<(String, Auth)>> {
    Ok(db
        .query_row(
            "SELECT url, auth FROM tool_backends WHERE name = ?1 AND removed_at IS NULL",
            [name],
            |r| Ok((r.get(0)?, Auth::column(r, 1)?)),
        )
        .optional()?)
}

/// The URL of backend `name`, if it exists (and is not removed).
///
/// # Errors
///
/// SQLite failures.
pub fn url(db: &Connection, name: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT url FROM tool_backends WHERE name = ?1 AND removed_at IS NULL",
            [name],
            |r| r.get(0),
        )
        .optional()?)
}

/// Every backend's name, in name order. A removed backend is none.
///
/// # Errors
///
/// SQLite failures.
pub fn backends(db: &Connection) -> Result<Vec<String>> {
    let mut stmt =
        db.prepare_cached("SELECT name FROM tool_backends WHERE removed_at IS NULL ORDER BY name")?;
    let names = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(names)
}

/// The words of `schema`'s `properties`, for the search index.
fn props(schema: &Value) -> String {
    let keys = schema.get("properties").and_then(Value::as_object);
    keys.map(|m| m.keys().cloned().collect::<Vec<_>>().join(" ")).unwrap_or_default()
}

/// A good `tools/list` of `backend` (`fleetd/gateway.md`, "Refresh"):
/// upserts each tool with `seen_at` and `read_only`, clears a `gone_at` of a tool listed
/// again, sets `gone_at` on a tool not listed, keeps the search index, and
/// appends `tool_catalog_refreshed` by `actor`.
///
/// # Errors
///
/// SQLite failures; a backend not in `tool_backends`, or removed.
pub fn refreshed(
    tx: &mut FleetTx<'_>,
    backend: &str,
    tools: &[Tool],
    actor: &Actor,
) -> Result<Counts> {
    let now = tx.now().as_millis();
    let db = tx.db();
    if url(db, backend)?.is_none() {
        return Err(FleetError::Storage { detail: format!("no tool backend {backend}") });
    }
    let mut listed = BTreeSet::new();
    let mut added = 0;
    for t in tools {
        let tool = format!("{backend}.{}", t.name);
        if !listed.insert(tool.clone()) {
            continue;
        }
        let before: Option<Option<i64>> = db
            .query_row("SELECT gone_at FROM tool_catalog WHERE tool = ?1", [&tool], |r| r.get(0))
            .optional()?;
        if before.is_none_or(|gone| gone.is_some()) {
            added += 1;
        }
        let schema = t.input_schema.to_string();
        let rowid: i64 = db.query_row(
            "INSERT INTO tool_catalog
               (tool, backend, name, description, input_schema, read_only, seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(tool) DO UPDATE SET description = excluded.description,
               input_schema = excluded.input_schema, read_only = excluded.read_only,
               seen_at = excluded.seen_at, gone_at = NULL
             RETURNING rowid",
            params![tool, backend, t.name, t.description, schema, t.read_only, now],
            |r| r.get(0),
        )?;
        db.execute("DELETE FROM tool_catalog_fts WHERE rowid = ?1", [rowid])?;
        db.execute(
            "INSERT INTO tool_catalog_fts (rowid, tool, description, props)
             VALUES (?1, ?2, ?3, ?4)",
            params![rowid, tool, t.description, props(&t.input_schema)],
        )?;
    }
    let mut stmt =
        db.prepare_cached("SELECT tool FROM tool_catalog WHERE backend = ?1 AND gone_at IS NULL")?;
    let offered: Vec<String> =
        stmt.query_map([backend], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    drop(stmt);
    let mut gone = 0;
    for tool in offered.iter().filter(|t| !listed.contains(*t)) {
        db.execute("UPDATE tool_catalog SET gone_at = ?2 WHERE tool = ?1", params![tool, now])?;
        gone += 1;
    }
    db.execute(
        "UPDATE tool_backends SET refreshed_at = ?2, error = NULL WHERE name = ?1",
        params![backend, now],
    )?;
    let counts = Counts { tools: listed.len() as u64, added, gone };
    let event = ToolCatalogRefreshed {
        backend: backend.into(),
        tools: counts.tools,
        added: counts.added,
        gone: counts.gone,
    };
    tx.append(actor, None, &event)?;
    Ok(counts)
}

/// A failed refresh: `tool_backends.error`. The catalog stays as it was.
/// A backend that does not exist, or that has been removed
/// (`removed_at`; `fleetd/gateway.md`, "Tables"), keeps its row as it is:
/// a removal wins over a refresh still in flight.
///
/// # Errors
///
/// SQLite failures.
pub fn refresh_failed(db: &Connection, backend: &str, error: &str) -> Result<()> {
    db.execute(
        "UPDATE tool_backends SET error = ?2 WHERE name = ?1 AND removed_at IS NULL",
        params![backend, error],
    )?;
    Ok(())
}

/// The catalog row of `tool` (`<backend>.<name>`), gone or not.
///
/// # Errors
///
/// SQLite failures.
pub fn entry(db: &Connection, tool: &str) -> Result<Option<Entry>> {
    Ok(db
        .query_row(
            "SELECT c.backend, c.name, b.url, c.gone_at, b.auth, c.read_only FROM tool_catalog c
             JOIN tool_backends b ON b.name = c.backend WHERE c.tool = ?1",
            [tool],
            |r| {
                Ok(Entry {
                    backend: r.get(0)?,
                    name: r.get(1)?,
                    url: r.get(2)?,
                    auth: Auth::column(r, 4)?,
                    gone_at: r.get::<_, Option<i64>>(3)?.map(Timestamp),
                    read_only: r.get(5)?,
                })
            },
        )
        .optional()?)
}

/// `query` as an FTS5 query that never has a syntax error: each word a
/// quoted phrase, any word may match; BM25 ranks hits with more words
/// first. Empty for a query with no word.
pub(super) fn fts_query(query: &str) -> String {
    let words: Vec<String> =
        query.split_whitespace().map(|w| format!("\"{}\"", w.replace('"', "\"\""))).collect();
    words.join(" OR ")
}

/// `GET /v1/tools/search` for `agent` (`fleetd/gateway.md`, "Search"):
/// BM25 over the catalog with no `gone_at`, every backend, each hit with
/// its status for `agent`, a caller's path, or for a run of `procedure`
/// ([`grants::of_caller`]). A query with no word lists the catalog by name.
///
/// # Errors
///
/// SQLite failures.
pub fn search(db: &Connection, agent: &str, procedure: Option<&str>, q: &Search) -> Result<Found> {
    let limit = i64::from(q.limit());
    let fts = fts_query(&q.q);
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<(String, String, String, bool)> {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    };
    let rows: Vec<(String, String, String, bool)> = if fts.is_empty() {
        let mut stmt = db.prepare_cached(
            "SELECT tool, description, input_schema, read_only FROM tool_catalog
             WHERE gone_at IS NULL ORDER BY tool LIMIT ?1",
        )?;
        stmt.query_map([limit], map)?.collect::<rusqlite::Result<_>>()?
    } else {
        let mut stmt = db.prepare_cached(
            "SELECT c.tool, c.description, c.input_schema, c.read_only FROM tool_catalog_fts
             JOIN tool_catalog c ON c.rowid = tool_catalog_fts.rowid
             WHERE tool_catalog_fts MATCH ?1 AND c.gone_at IS NULL
             ORDER BY bm25(tool_catalog_fts), c.tool LIMIT ?2",
        )?;
        stmt.query_map(params![fts, limit], map)?.collect::<rusqlite::Result<_>>()?
    };
    let grants = grants::of_caller(db, agent, procedure)?;
    let reads_only = super::reads_only(agent, procedure.is_some());
    let hits: Vec<Hit> = rows
        .into_iter()
        .map(|(tool, description, schema, read_only)| {
            let status = grants::status_for(&grants, &tool).1;
            Hit {
                writes: reads_only && !read_only && status == GrantStatus::Granted,
                status,
                input_schema: serde_json::from_str(&schema).unwrap_or(Value::String(schema)),
                tool,
                description,
            }
        })
        .collect();
    let backends = if hits.is_empty() { backends(db)? } else { Vec::new() };
    let grantee = procedure.map_or_else(|| grants::grantee(agent).to_owned(), grants::proc_grantee);
    Ok(Found { text: render(&grantee, &q.q, &hits, &backends) })
}
