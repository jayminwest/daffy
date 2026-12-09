//! [`FleetDb`]: `fleet.db`. Open, check, migrate, and fleetd's log.

use std::fs::{self, OpenOptions};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{Connection, OpenFlags, Row, TransactionBehavior, params};

use super::{Actor, FleetEvent, FleetKind, Result, Schema, schema};
use crate::log::PRAGMAS;
use crate::{Clock, Seq, Timestamp};

/// `fleet.db`, opened by fleetd. One writer: fleetd shares one `FleetDb`
/// behind a mutex and readers open their own.
pub struct FleetDb {
    conn: Connection,
    path: PathBuf,
    clock: Arc<dyn Clock>,
}

/// One write transaction: feature tables and `fleet_events` rows commit
/// together or not at all.
pub struct FleetTx<'a> {
    inner: rusqlite::Transaction<'a>,
    now: Timestamp,
}

fn seq_of(n: i64) -> Seq {
    // seq is a positive AUTOINCREMENT rowid.
    Seq(u64::try_from(n).unwrap_or(0))
}

impl FleetTx<'_> {
    /// Appends one `fleet_events` row with this transaction's time.
    ///
    /// # Errors
    ///
    /// Encoding and SQLite failures.
    pub fn append<K: FleetKind>(
        &mut self,
        actor: &Actor,
        agent: Option<&str>,
        payload: &K,
    ) -> Result<Seq> {
        let payload = serde_json::to_string(payload)?;
        self.inner.execute(
            "INSERT INTO fleet_events (ts, kind, v, actor, agent, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![self.now.as_millis(), K::KIND, K::V, actor.to_string(), agent, payload],
        )?;
        Ok(seq_of(self.inner.last_insert_rowid()))
    }

    /// The transaction's connection, for a feature's own tables. Never
    /// update or delete `fleet_events` rows through it.
    #[must_use]
    pub fn db(&self) -> &Connection {
        &self.inner
    }

    /// The time every row in this transaction gets.
    #[must_use]
    pub fn now(&self) -> Timestamp {
        self.now
    }
}

/// A filter of `fleet_events` rows for [`FleetDb::find`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Query<'a> {
    pub after: Seq,
    /// Rows at or after this time.
    pub since: Timestamp,
    pub kind: Option<&'a str>,
    /// Rows about this agent.
    pub agent: Option<&'a str>,
    pub limit: u32,
}

impl Default for Query<'_> {
    fn default() -> Self {
        Self { after: Seq(0), since: Timestamp(i64::MIN), kind: None, agent: None, limit: 1000 }
    }
}

const SELECT: &str = "SELECT seq, ts, kind, v, actor, agent, payload FROM fleet_events";

fn decode(r: &Row<'_>) -> rusqlite::Result<FleetEvent> {
    Ok(FleetEvent {
        seq: seq_of(r.get(0)?),
        ts: Timestamp(r.get(1)?),
        kind: r.get(2)?,
        v: r.get(3)?,
        actor: r.get(4)?,
        agent: r.get(5)?,
        payload: r.get(6)?,
    })
}

impl FleetDb {
    /// Opens `fleet.db` at `path`, making an empty one with mode `0600` if
    /// none is there (the first start of a fleet VM), and sets the pragmas
    /// of `agentd/startup.md`. Call [`FleetDb::check_integrity`] and
    /// [`FleetDb::migrate`] before any write.
    ///
    /// # Errors
    ///
    /// [`FleetError::Corrupt`](super::FleetError::Corrupt) when the file is
    /// not a DB; other IO and SQLite failures.
    pub fn open(path: &Path, clock: Arc<dyn Clock>) -> Result<Self> {
        if !path.exists() {
            OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
        }
        // A file restored by hand may have another mode; the DB holds Slack
        // app secrets (fleetd/slack.md).
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        for (name, value) in PRAGMAS {
            conn.pragma_update(None, name, value)?;
        }
        Ok(Self { conn, path: path.to_owned(), clock })
    }

    /// The DB file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Start step 2: `PRAGMA quick_check`.
    ///
    /// # Errors
    ///
    /// [`FleetError::Corrupt`](super::FleetError::Corrupt) with SQLite's
    /// findings.
    pub fn check_integrity(&self) -> Result<()> {
        let mut stmt = self.conn.prepare("PRAGMA quick_check")?;
        let found: Vec<String> =
            stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        if found == ["ok"] {
            return Ok(());
        }
        let detail = found.into_iter().take(5).collect::<Vec<_>>().join("; ");
        Err(super::FleetError::Corrupt { detail: format!("quick_check: {detail}") })
    }

    /// Start step 2: applies each schema's missing migrations, in the order
    /// given, in one transaction.
    ///
    /// # Errors
    ///
    /// SQLite failures; the DB is left at its old schema.
    pub fn migrate(&mut self, schemas: &[Schema]) -> Result<()> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        schema::apply(&tx, schemas)?;
        tx.commit()?;
        Ok(())
    }

    /// Runs `f` in one write transaction and commits if it returns `Ok`.
    ///
    /// # Errors
    ///
    /// The error of `f`, or a SQLite failure. Nothing is written then.
    pub fn transaction<T>(&mut self, f: impl FnOnce(&mut FleetTx<'_>) -> Result<T>) -> Result<T> {
        let now = self.clock.now();
        let inner = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut tx = FleetTx { inner, now };
        let out = f(&mut tx)?;
        tx.inner.commit()?;
        Ok(out)
    }

    /// Appends one `fleet_events` row and commits.
    ///
    /// # Errors
    ///
    /// As [`FleetTx::append`].
    pub fn append<K: FleetKind>(
        &mut self,
        actor: &Actor,
        agent: Option<&str>,
        payload: &K,
    ) -> Result<Seq> {
        self.transaction(|tx| tx.append(actor, agent, payload))
    }

    /// Up to `limit` `fleet_events` rows with `seq > after`, in seq order.
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn events(&self, after: Seq, limit: u32) -> Result<Vec<FleetEvent>> {
        let after = i64::try_from(after.get()).unwrap_or(i64::MAX);
        let mut stmt =
            self.conn.prepare_cached(&format!("{SELECT} WHERE seq > ?1 ORDER BY seq LIMIT ?2"))?;
        let rows = stmt.query_map(params![after, limit], decode)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The rows that match `q`, in seq order: `daffy fleet log` and
    /// `daffy fleet alerts`.
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn find(&self, q: &Query<'_>) -> Result<Vec<FleetEvent>> {
        let after = i64::try_from(q.after.get()).unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare_cached(&format!(
            "{SELECT} WHERE seq > ?1 AND ts >= ?2 AND (?3 IS NULL OR kind = ?3)
             AND (?4 IS NULL OR agent = ?4) ORDER BY seq LIMIT ?5"
        ))?;
        let rows =
            stmt.query_map(params![after, q.since.as_millis(), q.kind, q.agent, q.limit], decode)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// At most `limit` rows before `before` (from the last row when
    /// `None`), newest first: the dashboard's Events page.
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn newest(&self, before: Option<Seq>, limit: u32) -> Result<Vec<FleetEvent>> {
        let before = before.map_or(i64::MAX, |s| i64::try_from(s.get()).unwrap_or(i64::MAX));
        let mut stmt = self
            .conn
            .prepare_cached(&format!("{SELECT} WHERE seq < ?1 ORDER BY seq DESC LIMIT ?2"))?;
        let rows = stmt.query_map(params![before, limit], decode)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The last `fleet_events` row, if any.
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn last_event(&self) -> Result<Option<FleetEvent>> {
        let mut stmt = self.conn.prepare_cached(&format!("{SELECT} ORDER BY seq DESC LIMIT 1"))?;
        let mut rows = stmt.query_map([], decode)?;
        Ok(rows.next().transpose()?)
    }

    /// The connection, for a feature's reads. Writes go through
    /// [`FleetDb::transaction`].
    #[must_use]
    pub fn db(&self) -> &Connection {
        &self.conn
    }

    /// The clock every transaction reads.
    #[must_use]
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }
}
