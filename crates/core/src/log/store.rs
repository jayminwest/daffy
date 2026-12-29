//! [`Store`]: one agent's DB. Append, read, and the startup checks.

use std::ops::{Bound, RangeBounds};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params};

use super::{
    Agent, Event, LogError, NewEvent, Projection, Result, Source, StepLink, UpcastError, can_read,
    schema, upcast,
};
use crate::{Clock, Seq, Timestamp};

/// One agent's DB, opened by its only writer.
pub struct Store {
    pub(super) conn: Connection,
    path: PathBuf,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) projections: Vec<Box<dyn Projection>>,
    /// Whether the projection tables match `projections` (`open_projections`).
    pub(super) projections_ready: bool,
    /// Runs after each commit (`Store::on_commit`).
    on_commit: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// One write transaction. Every event appended through it, every projection
/// update and every extension write (`db()`) commit together or not at all.
pub struct Tx<'a> {
    inner: rusqlite::Transaction<'a>,
    now: Timestamp,
    pub(super) projections: &'a [Box<dyn Projection>],
}

fn to_i64(n: u64) -> Result<i64> {
    i64::try_from(n).map_err(|_| LogError::Storage { detail: format!("{n} is out of range") })
}

fn seq_of(n: i64) -> Seq {
    // seq is a positive AUTOINCREMENT rowid; a negative value cannot be stored.
    Seq(u64::try_from(n).unwrap_or(0))
}

/// Refuses a DB that a newer binary wrote: its `user_version` is past the
/// migrations this binary knows. Its log can hold a payload this binary
/// reads as another variant (an image body as text, `core/log.md`, "Blobs",
/// rule 9), and its next compaction would then delete a blob that a later
/// binary needs.
///
/// # Errors
///
/// [`LogError::TooNewSchema`] when the DB is from a newer binary; SQLite
/// failures.
fn check_format(conn: &Connection) -> Result<()> {
    let (found, known) = (schema::stored_version(conn)?, schema::version());
    if found > known { Err(LogError::TooNewSchema { found, known }) } else { Ok(()) }
}

impl Tx<'_> {
    /// Appends `event` in this transaction and runs every projection on it.
    ///
    /// # Errors
    ///
    /// SQLite failures, mapped to [`LogError`] (a full disk is `disk_full`).
    pub fn append(&mut self, event: NewEvent) -> Result<Seq> {
        let payload = event.kind.to_payload()?;
        let (name, v) = (event.kind.name(), event.kind.version());
        let seq = match event.step {
            StepLink::This => {
                let next: i64 = self.inner.query_row(
                    "SELECT COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'events'), 0) + 1",
                    [],
                    |r| r.get(0),
                )?;
                self.inner.execute(
                    "INSERT INTO events (seq, ts, kind, v, source, step_id, payload)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?1, ?6)",
                    params![next, self.now.as_millis(), name, v, event.source.as_str(), payload],
                )?;
                seq_of(next)
            }
            StepLink::None | StepLink::Of(_) => {
                let step_id = match event.step {
                    StepLink::Of(s) => Some(to_i64(s.get())?),
                    _ => None,
                };
                self.inner.execute(
                    "INSERT INTO events (ts, kind, v, source, step_id, payload)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![self.now.as_millis(), name, v, event.source.as_str(), step_id, payload],
                )?;
                seq_of(self.inner.last_insert_rowid())
            }
        };
        let step_id = match event.step {
            StepLink::None => None,
            StepLink::This => Some(seq),
            StepLink::Of(s) => Some(s),
        };
        let stored = Event { seq, ts: self.now, kind: event.kind, source: event.source, step_id };
        for p in self.projections {
            p.apply(&self.inner, &stored)?;
        }
        Ok(seq)
    }

    /// The transaction's connection, for writes that must commit with the
    /// events (blobs, projections). Never write to `events` through it.
    #[must_use]
    pub fn db(&self) -> &Connection {
        &self.inner
    }

    /// Writes the one `agent` row (a replica's, from its agent).
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn set_agent(&mut self, agent: &Agent) -> Result<()> {
        self.inner.execute("DELETE FROM agent", [])?;
        self.inner.execute(
            "INSERT INTO agent (name, epoch, created_at, parent) VALUES (?1, ?2, ?3, ?4)",
            params![agent.name, to_i64(agent.epoch)?, agent.created_at.as_millis(), agent.parent],
        )?;
        Ok(())
    }

    /// The time every event in this transaction gets as its `ts`.
    #[must_use]
    pub fn now(&self) -> Timestamp {
        self.now
    }
}

const SELECT: &str = "SELECT seq, ts, kind, v, source, step_id, payload FROM events";

/// One `events` row before its payload is upcast.
struct RawEvent {
    seq: Seq,
    ts: Timestamp,
    kind: String,
    v: u32,
    source: String,
    step_id: Option<Seq>,
    payload: String,
}

impl RawEvent {
    fn decode(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            seq: seq_of(row.get(0)?),
            ts: Timestamp(row.get(1)?),
            kind: row.get(2)?,
            v: row.get(3)?,
            source: row.get(4)?,
            step_id: row.get::<_, Option<i64>>(5)?.map(seq_of),
            payload: row.get(6)?,
        })
    }

    fn upcast(self) -> Result<Event> {
        let seq = self.seq;
        let kind = upcast(&self.kind, self.v, &self.payload).map_err(|e| match e {
            UpcastError::Unknown { kind, v } => LogError::TooNew { unknown: vec![(kind, v)] },
            decode @ UpcastError::Decode { .. } => {
                LogError::BadPayload { seq: seq.get(), source: decode }
            }
        })?;
        Ok(Event {
            seq,
            ts: self.ts,
            kind,
            source: Source::new(self.source),
            step_id: self.step_id,
        })
    }
}

/// Events with `lo <= seq <= hi` on `db`, in seq order, upcast.
pub(crate) fn read_on(db: &Connection, lo: i64, hi: i64) -> Result<Vec<Event>> {
    let mut stmt =
        db.prepare_cached(&format!("{SELECT} WHERE seq BETWEEN ?1 AND ?2 ORDER BY seq"))?;
    let rows = stmt.query_map([lo, hi], RawEvent::decode)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?.upcast()?);
    }
    Ok(out)
}

impl Store {
    /// The time of the store's clock.
    #[must_use]
    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// Makes a new agent DB at `path`: the schema and the `agent` row with
    /// epoch 1, in one transaction (`agentd init`).
    ///
    /// # Errors
    ///
    /// [`LogError::Exists`] when a file is at `path`; SQLite failures.
    pub fn create(path: &Path, name: &str, clock: Arc<dyn Clock>) -> Result<Self> {
        Self::create_row(path, name, None, clock)
    }

    /// [`Store::create`] for a child's DB: the `agent` row has `parent`
    /// (`core/children.md`, "Events").
    ///
    /// # Errors
    ///
    /// As [`Store::create`].
    pub fn create_child(
        path: &Path,
        name: &str,
        parent: &str,
        clock: Arc<dyn Clock>,
    ) -> Result<Self> {
        Self::create_row(path, name, Some(parent), clock)
    }

    fn create_row(
        path: &Path,
        name: &str,
        parent: Option<&str>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self> {
        if path.exists() {
            return Err(LogError::Exists { path: path.to_owned() });
        }
        let mut conn = Connection::open(path)?;
        schema::configure(&conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        schema::apply(&tx)?;
        tx.execute(
            "INSERT INTO agent (name, epoch, created_at, parent) VALUES (?1, 1, ?2, ?3)",
            params![name, clock.now().as_millis(), parent],
        )?;
        tx.commit()?;
        let mut store = Self::new(conn, path, clock);
        store.open_projections()?;
        Ok(store)
    }

    /// Makes a DB at `path` with the schema and no `agent` row: a replica
    /// (`agentd/replication.md`), which gets its row from the agent with
    /// [`Tx::set_agent`].
    ///
    /// # Errors
    ///
    /// [`LogError::Exists`] when a file is at `path`; SQLite failures.
    pub fn create_empty(path: &Path, clock: Arc<dyn Clock>) -> Result<Self> {
        if path.exists() {
            return Err(LogError::Exists { path: path.to_owned() });
        }
        let mut conn = Connection::open(path)?;
        schema::configure(&conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        schema::apply(&tx)?;
        tx.commit()?;
        let mut store = Self::new(conn, path, clock);
        store.open_projections()?;
        Ok(store)
    }

    /// Opens the agent DB at `path` and sets the pragmas. Never creates one.
    /// A DB that a newer binary wrote is refused before any read or write:
    /// its `user_version` is past this binary's migrations.
    ///
    /// # Errors
    ///
    /// [`LogError::NotFound`] only when no file is at `path`;
    /// [`LogError::TooNewSchema`] when a newer binary wrote the DB;
    /// [`LogError::Storage`] when its metadata cannot be read (a parent
    /// directory it cannot search); [`LogError::Corrupt`] when the file is
    /// not a DB; other SQLite failures.
    pub fn open(path: &Path, clock: Arc<dyn Clock>) -> Result<Self> {
        match std::fs::metadata(path) {
            Ok(m) if m.is_file() => {}
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(LogError::Storage { detail: format!("{}: {e}", path.display()) });
            }
            _ => return Err(LogError::NotFound { path: path.to_owned() }),
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        schema::configure(&conn)?;
        check_format(&conn)?;
        Ok(Self::new(conn, path, clock))
    }

    /// A store with the built-in projections, not yet opened.
    fn new(conn: Connection, path: &Path, clock: Arc<dyn Clock>) -> Self {
        let projections = super::projection::builtin();
        Self {
            conn,
            path: path.to_owned(),
            clock,
            projections,
            projections_ready: false,
            on_commit: None,
        }
    }

    /// The connection, for reads in sibling modules (blobs, outputs).
    pub(super) fn conn(&self) -> &Connection {
        &self.conn
    }

    /// The connection, for reads of the projection tables a module owns
    /// (for example a reader's own `Store`). Never write through it: writes
    /// go through [`Store::transaction`].
    #[must_use]
    pub fn db(&self) -> &Connection {
        &self.conn
    }

    /// The DB file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Startup step 3: `PRAGMA quick_check`, then invariant 10 (every blob
    /// that an event at or after the head refers to exists). Call it before
    /// any append.
    ///
    /// # Errors
    ///
    /// [`LogError::Corrupt`] with SQLite's findings.
    pub fn check_integrity(&self) -> Result<()> {
        let mut stmt = self.conn.prepare("PRAGMA quick_check")?;
        let found: Vec<String> =
            stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        if found == ["ok"] {
            return self.check_blobs();
        }
        let detail = found.into_iter().take(5).collect::<Vec<_>>().join("; ");
        Err(LogError::Corrupt { detail: format!("quick_check: {detail}") })
    }

    /// Startup step 4: every `(kind, v)` in the log can be read by this binary.
    ///
    /// # Errors
    ///
    /// [`LogError::TooNew`] listing every pair it cannot read.
    pub fn check_versions(&self) -> Result<()> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT kind, v FROM events ORDER BY kind, v")?;
        let pairs: Vec<(String, u32)> =
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        let unknown: Vec<_> = pairs.into_iter().filter(|(k, v)| !can_read(k, *v)).collect();
        if unknown.is_empty() { Ok(()) } else { Err(LogError::TooNew { unknown }) }
    }

    /// Startup step 5: applies the additive migrations this DB lacks.
    ///
    /// # Errors
    ///
    /// SQLite failures; the DB is left at its old schema.
    pub fn migrate(&mut self) -> Result<()> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        schema::apply(&tx)?;
        tx.commit()?;
        Ok(())
    }

    /// The `agent` row.
    ///
    /// # Errors
    ///
    /// [`LogError::Corrupt`] when the row is missing; SQLite failures.
    pub fn agent(&self) -> Result<Agent> {
        self.conn
            .query_row("SELECT name, epoch, created_at, parent FROM agent LIMIT 1", [], |r| {
                let epoch: i64 = r.get(1)?;
                let epoch = u64::try_from(epoch).unwrap_or(0);
                let created_at = Timestamp(r.get(2)?);
                Ok(Agent { name: r.get(0)?, epoch, created_at, parent: r.get(3)? })
            })
            .optional()?
            .ok_or_else(|| LogError::Corrupt { detail: "the agent row is missing".into() })
    }

    /// Calls `f` after each commit, on the committing thread: the wake of
    /// readers that must see each event soon (replication). `f` must not
    /// block.
    pub fn on_commit(&mut self, f: Arc<dyn Fn() + Send + Sync>) {
        self.on_commit = Some(f);
    }

    /// Adds a projection that every later append updates in its transaction.
    /// The next write first runs [`Store::open_projections`].
    pub fn add_projection(&mut self, projection: Box<dyn Projection>) {
        self.projections.push(projection);
        self.projections_ready = false;
    }

    /// Runs `f` in one write transaction and commits if it returns `Ok`.
    /// Every event in it gets the same `ts`.
    ///
    /// # Errors
    ///
    /// The error of `f`, or a SQLite failure. Nothing is written then.
    pub fn transaction<T>(&mut self, f: impl FnOnce(&mut Tx<'_>) -> Result<T>) -> Result<T> {
        if !self.projections_ready {
            self.open_projections()?;
        }
        let now = self.clock.now();
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut tx = Tx { inner: tx, now, projections: &self.projections };
        let out = f(&mut tx)?;
        crate::failpoint::hit(crate::failpoint::BEFORE_COMMIT);
        tx.inner.commit()?;
        crate::failpoint::hit(crate::failpoint::AFTER_COMMIT);
        if let Some(f) = &self.on_commit {
            f();
        }
        Ok(out)
    }

    /// Writes one event and commits. Returns its seq.
    ///
    /// # Errors
    ///
    /// SQLite failures; nothing is written then.
    pub fn append(&mut self, event: NewEvent) -> Result<Seq> {
        self.transaction(|tx| tx.append(event))
    }

    /// Writes several events in one transaction, in order.
    ///
    /// # Errors
    ///
    /// SQLite failures; none of the events is written then.
    pub fn append_all(&mut self, events: Vec<NewEvent>) -> Result<Vec<Seq>> {
        self.transaction(|tx| events.into_iter().map(|e| tx.append(e)).collect())
    }

    /// Events by seq range, in seq order, upcast to the current types.
    ///
    /// # Errors
    ///
    /// [`LogError::TooNew`] or [`LogError::BadPayload`] for an event this
    /// binary cannot read; SQLite failures.
    pub fn read(&self, range: impl RangeBounds<Seq>) -> Result<Vec<Event>> {
        let lo = match range.start_bound() {
            Bound::Included(s) => to_i64(s.get())?,
            Bound::Excluded(s) => to_i64(s.get())?.saturating_add(1),
            Bound::Unbounded => 0,
        };
        let hi = match range.end_bound() {
            Bound::Included(s) => to_i64(s.get())?,
            Bound::Excluded(s) => to_i64(s.get())?.saturating_sub(1),
            Bound::Unbounded => i64::MAX,
        };
        read_on(&self.conn, lo, hi)
    }

    /// Events after `head`. Used by context.
    ///
    /// # Errors
    ///
    /// As [`Store::read`].
    pub fn tail(&self, head: Seq) -> Result<Vec<Event>> {
        self.read((Bound::Excluded(head), Bound::Unbounded))
    }

    /// The last event, if any.
    ///
    /// # Errors
    ///
    /// As [`Store::read`].
    pub fn last(&self) -> Result<Option<Event>> {
        let max: Option<i64> =
            self.conn.query_row("SELECT MAX(seq) FROM events", [], |r| r.get(0))?;
        match max {
            Some(m) => Ok(self.read(seq_of(m)..=seq_of(m))?.pop()),
            None => Ok(None),
        }
    }

    /// `PRAGMA wal_checkpoint(TRUNCATE)`, run after each `compaction_completed`.
    ///
    /// # Errors
    ///
    /// SQLite failures.
    pub fn checkpoint(&self) -> Result<()> {
        self.conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }
}
