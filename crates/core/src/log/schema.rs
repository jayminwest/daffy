//! The DB schema, its migrations and the connection settings
//! (`core/log.md`, "Data"; `agentd/startup.md`, "SQLite settings").
//!
//! Migrations only add tables, indexes or columns (`core/log.md` invariant 7).
//! `PRAGMA user_version` is the number of migrations applied. A new migration
//! goes at the end of [`MIGRATIONS`]; an existing one never changes.

use rusqlite::Connection;

use super::Result;

/// Set on every open, in this order.
pub const PRAGMAS: &[(&str, &str)] = &[
    ("journal_mode", "WAL"),
    ("synchronous", "FULL"),
    ("foreign_keys", "ON"),
    ("busy_timeout", "5000"),
    ("wal_autocheckpoint", "1000"),
];

/// Every migration, in order. Each is one or more additive statements.
pub const MIGRATIONS: &[&str] = &[
    // 1: the log and the agent row.
    "CREATE TABLE events (
       seq     INTEGER PRIMARY KEY AUTOINCREMENT,
       ts      INTEGER NOT NULL,
       kind    TEXT    NOT NULL,
       v       INTEGER NOT NULL,
       source  TEXT    NOT NULL,
       step_id INTEGER REFERENCES events(seq),
       payload TEXT    NOT NULL
     );
     CREATE INDEX events_step_id ON events(step_id) WHERE step_id IS NOT NULL;
     CREATE INDEX events_kind ON events(kind, v);
     CREATE TABLE agent (
       name       TEXT    NOT NULL,
       epoch      INTEGER NOT NULL,
       created_at INTEGER NOT NULL
     );",
    // 2: blobs (core/log.md, "Blobs").
    "CREATE TABLE blobs (
       hash  TEXT    PRIMARY KEY,
       size  INTEGER NOT NULL,
       bytes BLOB    NOT NULL
     );",
    // 3: the restores a DB came from (agentd/replication.md, "Restore").
    "CREATE TABLE restores (
       epoch          INTEGER NOT NULL,
       replicated_seq INTEGER NOT NULL,
       agent_seq      INTEGER NOT NULL,
       restored_at    INTEGER NOT NULL
     );",
    // 4: a child's parent (core/children.md, "Events"). NULL: an agent.
    "ALTER TABLE agent ADD COLUMN parent TEXT;",
];

/// The schema version this binary writes: `user_version` after every
/// migration.
#[must_use]
pub fn version() -> u32 {
    u32::try_from(MIGRATIONS.len()).unwrap_or(u32::MAX)
}

/// The `user_version` of `conn`: the number of migrations its DB has applied.
///
/// # Errors
///
/// SQLite failures.
pub fn stored_version(conn: &Connection) -> Result<u32> {
    Ok(conn.pragma_query_value(None, "user_version", |r| r.get(0))?)
}

/// Applies [`PRAGMAS`].
pub fn configure(conn: &Connection) -> Result<()> {
    for (name, value) in PRAGMAS {
        conn.pragma_update(None, name, value)?;
    }
    Ok(())
}

/// Applies each migration past `user_version`. Call it in a transaction: the
/// migrations and the new `user_version` then commit together.
///
/// A DB from a newer binary (a higher `user_version`) never gets here:
/// `Store::open` refuses it ([`version`]), because a newer log can hold a
/// payload this binary reads as another variant.
pub fn apply(conn: &Connection) -> Result<()> {
    let applied = usize::try_from(stored_version(conn)?).unwrap_or(usize::MAX);
    if applied >= MIGRATIONS.len() {
        return Ok(());
    }
    for sql in &MIGRATIONS[applied..] {
        conn.execute_batch(sql)?;
    }
    conn.pragma_update(None, "user_version", version())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Invariant 7: every statement only adds.
    #[test]
    fn migrations_are_additive_only() {
        let additive =
            ["CREATE TABLE ", "CREATE INDEX ", "CREATE VIRTUAL TABLE ", "CREATE UNIQUE INDEX "];
        for (i, sql) in MIGRATIONS.iter().enumerate() {
            for stmt in sql.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                let upper = stmt.to_uppercase();
                let ok = additive.iter().any(|p| upper.starts_with(p))
                    || (upper.starts_with("ALTER TABLE ") && upper.contains(" ADD COLUMN "));
                assert!(ok, "migration {} is not additive: {stmt}", i + 1);
            }
        }
    }

    #[test]
    fn settings_hold_after_configure() {
        let dir = tempfile::tempdir().unwrap();
        let conn = Connection::open(dir.path().join("t.db")).unwrap();
        configure(&conn).unwrap();
        let get = |p: &str| -> String {
            conn.pragma_query_value(None, p, |r| r.get::<_, rusqlite::types::Value>(0))
                .map(|v| match v {
                    rusqlite::types::Value::Integer(i) => i.to_string(),
                    rusqlite::types::Value::Text(t) => t,
                    other => format!("{other:?}"),
                })
                .unwrap()
        };
        assert_eq!(get("journal_mode"), "wal");
        assert_eq!(get("synchronous"), "2"); // FULL
        assert_eq!(get("foreign_keys"), "1");
        assert_eq!(get("busy_timeout"), "5000");
        assert_eq!(get("wal_autocheckpoint"), "1000");
    }

    #[test]
    fn apply_is_idempotent_and_never_downgrades_a_newer_schema() {
        let conn = Connection::open_in_memory().unwrap();
        apply(&conn).unwrap();
        apply(&conn).unwrap();
        let v: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(v, version());
        // `Store::open` refuses a newer DB; `apply` on its own still leaves
        // one as it is.
        conn.pragma_update(None, "user_version", version() + 5).unwrap();
        apply(&conn).unwrap();
        let v: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(v, version() + 5);
    }

    #[test]
    fn fts5_is_compiled_in() {
        // core/log.md: the search index (FTS5, BM25) exists from M0.
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE VIRTUAL TABLE t USING fts5(body)").unwrap();
    }
}
