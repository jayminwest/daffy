//! The tool gateway's tables and decisions (`fleetd/gateway.md`): the
//! backends, the catalog with its search index, the grants and the record
//! of each call. fleetd's `gateway` feature owns the IO: the routes, the
//! replica wait of check 2 and the backend sends. The wire and the texts
//! are [`crate::codemode`]'s.
//!
//! - [`logged`]: check 2 on the agent's replica, once per poll.
//! - [`claim`]: checks 3-7 and the `sent` row, in one transaction, so
//!   two requests with one key never both reach the backend.
//! - [`finish`]: the backend's answer into the row; [`recover`]: every
//!   `sent` row to `unknown` at start; [`answer_of`]: a row's answer.
//! - [`catalog`]: backends, the catalog upsert of a refresh, and
//!   [`catalog::search`] (BM25, each hit with its status for the caller).
//! - [`grants`]: one agent's rows, [`grants::grant`] and
//!   [`grants::revoke`], each with its `fleet_events` row.
//! - [`backends`]: the `gateway.backend_hosts` check, the backends due a
//!   refresh, and the failed refresh that starts an outage.
//! - [`builtin`]: fleetd's own backend `fleet`: its compiled catalog, the
//!   parse of a call and the render of its answer.
//! - [`mcp`]: the pure half of the MCP client (requests, answers, SSE,
//!   the result mapping).
//! - [`admin`]: the operator's reads and changes (`daffy tools`, the
//!   dashboard), each name checked, each refusal an [`admin::GatewayError`].
//!
//! Every function takes the connection of a [`FleetDb`] or of a
//! [`FleetTx`], so the caller picks the transaction.
//!
//! [`FleetDb`]: crate::fleet::FleetDb
//! [`FleetTx`]: crate::fleet::FleetTx

pub mod admin;
pub mod backends;
pub mod builtin;
pub mod catalog;
mod check;
pub mod grants;
pub mod mcp;
mod record;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

use super::{FleetKind, Schema};

pub use check::{Logged, Missing, gate, logged};
pub use record::{
    Claim, Claimed, Reply, RunClaim, Target, answer_of, claim, finish, reads_only, recover,
};

/// The gateway feature's tables (`fleetd/gateway.md`, "Tables").
/// `tool_catalog_fts` is kept by [`catalog::refreshed`]: its rowid is the
/// `tool_catalog` row's, `props` the input schema's property names.
pub const SCHEMA: Schema = Schema {
    feature: "gateway",
    migrations: &[
        // 1: fleetd/gateway.md, "Tables".
        "CREATE TABLE tool_backends (
           name         TEXT PRIMARY KEY,
           url          TEXT NOT NULL,
           added_at     INTEGER NOT NULL,
           added_by     TEXT NOT NULL,
           refreshed_at INTEGER,
           error        TEXT
         );
         CREATE TABLE tool_catalog (
           tool         TEXT PRIMARY KEY,
           backend      TEXT NOT NULL REFERENCES tool_backends(name),
           name         TEXT NOT NULL,
           description  TEXT NOT NULL,
           input_schema TEXT NOT NULL,
           seen_at      INTEGER NOT NULL,
           gone_at      INTEGER
         );
         CREATE VIRTUAL TABLE tool_catalog_fts USING fts5(
           tool,
           description,
           props,
           tokenize = 'unicode61 remove_diacritics 2'
         );
         CREATE TABLE tool_grants (
           agent      TEXT NOT NULL,
           pattern    TEXT NOT NULL,
           granted_at INTEGER,
           granted_by TEXT,
           revoked_at INTEGER,
           revoked_by TEXT,
           reason     TEXT,
           PRIMARY KEY (agent, pattern)
         );
         CREATE TABLE gateway_calls (
           key         TEXT PRIMARY KEY,
           agent       TEXT NOT NULL,
           step_id     INTEGER NOT NULL,
           n           INTEGER NOT NULL,
           tool        TEXT NOT NULL,
           args_hash   TEXT NOT NULL,
           started_at  INTEGER NOT NULL,
           state       TEXT NOT NULL,
           outcome     TEXT,
           result      TEXT,
           duration_ms INTEGER
         );
         CREATE INDEX gateway_calls_agent_time ON gateway_calls(agent, started_at);",
        // 2: a removed backend keeps its row: `tool_catalog` references
        // it, and its tools answer `gone`.
        "ALTER TABLE tool_backends ADD COLUMN removed_at INTEGER;
         ALTER TABLE tool_backends ADD COLUMN removed_by TEXT;",
        // 3: MCP's `readOnlyHint`; a row from before it reads as a write
        // until the next refresh.
        "ALTER TABLE tool_catalog ADD COLUMN read_only INTEGER NOT NULL DEFAULT 0;",
        // 4: how fleetd reaches a backend (`fleetd/github-app.md`,
        // invariant 7). The expand step of O13: every row so far, and every
        // row a binary before this one adds, is `integration`; a binary
        // before this one reads no `auth` and leaves the column alone.
        "ALTER TABLE tool_backends ADD COLUMN auth TEXT NOT NULL DEFAULT 'integration';",
    ],
};

/// Kind `tool_granted`: the row's `agent` may call `pattern`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolGranted {
    pub pattern: String,
}

impl FleetKind for ToolGranted {
    const KIND: &'static str = "tool_granted";
    const V: u32 = 1;
}

/// Kind `tool_revoked`: the row's `agent` may no longer call `pattern`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRevoked {
    pub pattern: String,
    pub reason: String,
}

impl FleetKind for ToolRevoked {
    const KIND: &'static str = "tool_revoked";
    const V: u32 = 1;
}

/// Kind `tool_backend_added`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolBackendAdded {
    pub name: String,
    pub url: String,
}

impl FleetKind for ToolBackendAdded {
    const KIND: &'static str = "tool_backend_added";
    const V: u32 = 1;
}

/// Kind `tool_backend_set`: backend `name` is at `url` with `auth` now
/// (`daffy tools backend set`); its name, catalog and grants stay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolBackendSet {
    pub name: String,
    pub url: String,
    pub auth: backends::Auth,
}

impl FleetKind for ToolBackendSet {
    const KIND: &'static str = "tool_backend_set";
    const V: u32 = 1;
}

/// Kind `tool_backend_removed`: `name` is no backend now; its `gone`
/// tools got a `gone_at`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolBackendRemoved {
    pub name: String,
    pub gone: u64,
}

impl FleetKind for ToolBackendRemoved {
    const KIND: &'static str = "tool_backend_removed";
    const V: u32 = 1;
}

/// Kind `tool_catalog_refreshed`: a good `tools/list` of `backend`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCatalogRefreshed {
    pub backend: String,
    /// Tools the backend lists now.
    pub tools: u64,
    /// Tools new to the catalog, or back after a `gone_at`.
    pub added: u64,
    /// Tools that got a `gone_at` in this refresh.
    pub gone: u64,
}

impl FleetKind for ToolCatalogRefreshed {
    const KIND: &'static str = "tool_catalog_refreshed";
    const V: u32 = 1;
}
