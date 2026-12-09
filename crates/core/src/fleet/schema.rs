//! `fleet.db`'s schema: one [`Schema`] per fleetd feature
//! (`fleetd/supervision.md`, "Data").
//!
//! Each feature owns its migration list. `fleet_schema` counts the
//! migrations applied per feature, so a feature adds its list without
//! touching another's, and the order of two features' lists never matters
//! to either. Migrations only add tables, indexes or columns; an existing
//! one never changes. A new migration goes at the end of its feature's list.

use rusqlite::{Connection, OptionalExtension, params};

use super::Result;

/// A feature's migrations, in order. `feature` is the key in
/// `fleet_schema`: never rename it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schema {
    pub feature: &'static str,
    pub migrations: &'static [&'static str],
}

/// fleetd's own tables (`fleetd/supervision.md`, "fleetd's log" and "State
/// tables"). Every other feature may refer to them.
pub const BASE: Schema = Schema {
    feature: "fleet",
    migrations: &[
        // 1: fleetd's log and the supervision state.
        "CREATE TABLE fleet_events (
           seq     INTEGER PRIMARY KEY AUTOINCREMENT,
           ts      INTEGER NOT NULL,
           kind    TEXT    NOT NULL,
           v       INTEGER NOT NULL,
           actor   TEXT    NOT NULL,
           agent   TEXT,
           payload TEXT    NOT NULL
         );
         CREATE INDEX fleet_events_agent ON fleet_events(agent, seq) WHERE agent IS NOT NULL;
         CREATE INDEX fleet_events_kind ON fleet_events(kind, seq);
         CREATE TABLE fleet_state (
           kill_switch  INTEGER NOT NULL,
           fleet_budget INTEGER
         );
         INSERT INTO fleet_state (kill_switch, fleet_budget) VALUES (0, NULL);
         CREATE TABLE holds (
           agent  TEXT    PRIMARY KEY,
           since  INTEGER NOT NULL,
           reason TEXT    NOT NULL
         );
         CREATE TABLE commands (
           id      INTEGER PRIMARY KEY,
           agent   TEXT    NOT NULL,
           op      TEXT    NOT NULL,
           reason  TEXT    NOT NULL,
           queued  INTEGER NOT NULL,
           applied INTEGER
         );
         CREATE INDEX commands_agent ON commands(agent, id);",
        // 2: who a command is by (`fleetd/dashboard.md`, "Commands to agentd").
        "ALTER TABLE commands ADD COLUMN by TEXT NOT NULL DEFAULT 'fleetd';",
        // 3: the dashboard's chart reads by day (`fleetd/dashboard.md`, "Charts").
        "CREATE INDEX fleet_events_ts ON fleet_events(ts);",
    ],
};

const TRACKING: &str = "CREATE TABLE IF NOT EXISTS fleet_schema (
       feature TEXT    PRIMARY KEY,
       applied INTEGER NOT NULL
     )";

/// Applies each schema's migrations past its count in `fleet_schema`, in
/// the order given. Call it in a transaction: the migrations and the new
/// counts then commit together. A feature with more migrations than this
/// binary knows (a newer fleetd ran) is left as it is: they only add.
pub(super) fn apply(conn: &Connection, schemas: &[Schema]) -> Result<()> {
    conn.execute_batch(TRACKING)?;
    for schema in schemas {
        let applied: Option<i64> = conn
            .query_row(
                "SELECT applied FROM fleet_schema WHERE feature = ?1",
                [schema.feature],
                |r| r.get(0),
            )
            .optional()?;
        let applied = usize::try_from(applied.unwrap_or(0)).unwrap_or(usize::MAX);
        if applied >= schema.migrations.len() {
            continue;
        }
        for sql in &schema.migrations[applied..] {
            conn.execute_batch(sql)?;
        }
        let count = i64::try_from(schema.migrations.len()).unwrap_or(i64::MAX);
        conn.execute(
            "INSERT INTO fleet_schema (feature, applied) VALUES (?1, ?2)
             ON CONFLICT(feature) DO UPDATE SET applied = excluded.applied",
            params![schema.feature, count],
        )?;
    }
    Ok(())
}

impl Schema {
    /// The first statement that does not only add (tables, indexes,
    /// columns, rows), with its migration number from 1. Each feature's
    /// tests assert `None`.
    #[must_use]
    pub fn non_additive(&self) -> Option<(usize, &'static str)> {
        let ok =
            ["CREATE TABLE ", "CREATE INDEX ", "CREATE VIRTUAL TABLE ", "CREATE UNIQUE INDEX "];
        self.migrations.iter().enumerate().find_map(|(i, sql)| {
            sql.split(';').map(str::trim).filter(|s| !s.is_empty()).find_map(|stmt| {
                let upper = stmt.to_uppercase();
                let adds = ok.iter().any(|p| upper.starts_with(p))
                    || upper.starts_with("INSERT INTO ")
                    || (upper.starts_with("ALTER TABLE ") && upper.contains(" ADD COLUMN "));
                (!adds).then_some((i + 1, stmt))
            })
        })
    }
}
