//! Projection framework behavior (`core/log.md`, invariant 9;
//! `agentd/startup.md` step 6).

use rusqlite::{Connection, params};

use super::*;
use crate::log::tests::{fixture, samples};
use crate::log::{EventKind, NewEvent, StepLink};

/// Counts events per kind; deletes the `agent_resumed` row on each
/// `agent_paused`, so the table sees updates and deletes, not only inserts.
struct Counts {
    version: u32,
}

impl Projection for Counts {
    fn name(&self) -> &'static str {
        "counts"
    }

    fn version(&self) -> u32 {
        self.version
    }

    fn tables(&self) -> &'static [&'static str] {
        &["counts"]
    }

    fn schema(&self) -> &'static str {
        "CREATE TABLE counts (kind TEXT PRIMARY KEY, n INTEGER NOT NULL, last INTEGER NOT NULL)"
    }

    fn apply(&self, db: &Connection, event: &Event) -> Result<()> {
        let seq = i64::try_from(event.seq.get()).unwrap();
        db.execute(
            "INSERT INTO counts (kind, n, last) VALUES (?1, 1, ?2)
             ON CONFLICT (kind) DO UPDATE SET n = n + 1, last = ?2",
            params![event.kind.name(), seq],
        )?;
        if matches!(event.kind, EventKind::AgentPaused(_)) {
            db.execute("DELETE FROM counts WHERE kind = 'agent_resumed'", [])?;
        }
        Ok(())
    }
}

fn counts(path: &std::path::Path) -> Vec<(String, i64)> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn.prepare("SELECT kind, n FROM counts ORDER BY kind").unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// One row per kind seen: a second projection, so that a test can tell the
/// projection a rebuild remakes from the ones it leaves alone.
struct Marks {
    version: u32,
}

impl Projection for Marks {
    fn name(&self) -> &'static str {
        "marks"
    }

    fn version(&self) -> u32 {
        self.version
    }

    fn tables(&self) -> &'static [&'static str] {
        &["marks"]
    }

    fn schema(&self) -> &'static str {
        "CREATE TABLE marks (kind TEXT PRIMARY KEY)"
    }

    fn apply(&self, db: &Connection, event: &Event) -> Result<()> {
        db.execute("INSERT OR IGNORE INTO marks (kind) VALUES (?1)", params![event.kind.name()])?;
        Ok(())
    }
}

fn marks(path: &std::path::Path) -> Vec<String> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn.prepare("SELECT kind FROM marks ORDER BY kind").unwrap();
    stmt.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

fn fts_rows(path: &std::path::Path) -> i64 {
    let conn = Connection::open(path).unwrap();
    conn.query_row("SELECT COUNT(*) FROM events_fts", [], |r| r.get(0)).unwrap()
}

/// Every sample kind, twice, part of them in a step.
fn write_every_kind(store: &mut Store) {
    let mut kinds = samples::full();
    kinds.extend(samples::minimal());
    let step = store.append(NewEvent::new(kinds.remove(0)).step(StepLink::This)).unwrap();
    for (i, kind) in kinds.into_iter().enumerate() {
        let e = NewEvent::new(kind);
        let e = if i % 2 == 0 { e.step(StepLink::Of(step)) } else { e };
        store.append(e).unwrap();
    }
}

/// core/log.md: given any log, when the projections are dropped and rebuilt,
/// then every projection table is identical to the table before the drop.
#[test]
fn a_rebuild_reproduces_every_projection_table() {
    let (fx, mut store) = fixture();
    store.add_projection(Box::new(Counts { version: 1 }));
    write_every_kind(&mut store);
    let before = (counts(&fx.path), fts_rows(&fx.path));
    assert!(before.1 > 0, "the samples have indexed text");
    assert!(store.projections_match_rebuild().unwrap());

    store.rebuild_projections().unwrap();
    assert_eq!((counts(&fx.path), fts_rows(&fx.path)), before);
    assert!(store.projections_match_rebuild().unwrap());
    assert!(!store.open_projections().unwrap(), "versions are current after a rebuild");
}

#[test]
fn a_table_that_drifts_from_the_log_fails_the_check_and_the_check_changes_nothing() {
    let (fx, mut store) = fixture();
    store.add_projection(Box::new(Counts { version: 1 }));
    write_every_kind(&mut store);
    Connection::open(&fx.path).unwrap().execute("UPDATE counts SET n = 99", []).unwrap();
    let drifted = counts(&fx.path);
    assert!(!store.projections_match_rebuild().unwrap());
    assert_eq!(counts(&fx.path), drifted, "the check rolls back its rebuild");
    store.rebuild_projections().unwrap();
    assert!(store.projections_match_rebuild().unwrap());
}

/// agentd/startup.md: given a projection schema change, then startup
/// rebuilds the projections, and they equal a rebuild from the log.
#[test]
fn a_version_change_rebuilds_at_open() {
    let (fx, mut store) = fixture();
    store.add_projection(Box::new(Counts { version: 1 }));
    write_every_kind(&mut store);
    drop(store);

    // Same versions: no rebuild.
    let mut store = Store::open(&fx.path, fx.clock.clone()).unwrap();
    store.add_projection(Box::new(Counts { version: 1 }));
    assert!(!store.open_projections().unwrap());
    drop(store);

    // A changed version, and a table that a rebuild would fix.
    Connection::open(&fx.path).unwrap().execute("DELETE FROM counts", []).unwrap();
    let mut store = Store::open(&fx.path, fx.clock.clone()).unwrap();
    store.add_projection(Box::new(Counts { version: 2 }));
    assert!(store.open_projections().unwrap());
    assert_ne!(counts(&fx.path), vec![]);
    assert!(store.projections_match_rebuild().unwrap());
}

/// core/log.md, "Projection tables": given two current projections and one
/// whose version changed, then startup rebuilds only that one, and the other
/// keeps its rows and its version.
#[test]
fn a_version_change_rebuilds_only_that_projection() {
    let (fx, mut store) = fixture();
    store.add_projection(Box::new(Counts { version: 1 }));
    store.add_projection(Box::new(Marks { version: 1 }));
    write_every_kind(&mut store);
    let counts_before = counts(&fx.path);
    let marks_before = marks(&fx.path);
    drop(store);

    // A row that no replay of the log makes, and rows that a rebuild restores.
    let conn = Connection::open(&fx.path).unwrap();
    conn.execute("INSERT INTO marks (kind) VALUES ('sentinel')", []).unwrap();
    conn.execute("DELETE FROM counts", []).unwrap();
    drop(conn);

    let mut store = Store::open(&fx.path, fx.clock.clone()).unwrap();
    store.add_projection(Box::new(Counts { version: 2 }));
    store.add_projection(Box::new(Marks { version: 1 }));
    assert!(store.open_projections().unwrap());
    assert_eq!(counts(&fx.path), counts_before, "the stale projection is rebuilt from the log");
    let marks_after = marks(&fx.path);
    assert!(
        marks_after.iter().any(|k| k.as_str() == "sentinel"),
        "the current projection is not rebuilt"
    );
    assert_eq!(marks_after.len(), marks_before.len() + 1, "only the row the test wrote is new");
    assert!(!store.open_projections().unwrap(), "every version is current after the rebuild");

    Connection::open(&fx.path)
        .unwrap()
        .execute("DELETE FROM marks WHERE kind = 'sentinel'", [])
        .unwrap();
    assert!(store.projections_match_rebuild().unwrap());
}

/// core/log.md, "Projection tables": given a DB with no projection tables or
/// no version row, then startup builds every registered projection from the
/// log.
#[test]
fn a_fresh_db_builds_every_projection() {
    let (fx, mut store) = fixture();
    store.add_projection(Box::new(Counts { version: 1 }));
    store.add_projection(Box::new(Marks { version: 1 }));
    write_every_kind(&mut store);
    assert!(!counts(&fx.path).is_empty(), "counts built from the log");
    assert!(!marks(&fx.path).is_empty(), "marks built from the log");
    assert!(fts_rows(&fx.path) > 0, "the search index built from the log");
    assert!(!store.open_projections().unwrap(), "no projection is stale after the build");
    let counts_before = counts(&fx.path);
    let marks_before = marks(&fx.path);
    drop(store);

    // A DB that records no version at all: every registered projection is stale.
    Connection::open(&fx.path).unwrap().execute("DELETE FROM projection_versions", []).unwrap();
    let mut store = Store::open(&fx.path, fx.clock.clone()).unwrap();
    store.add_projection(Box::new(Counts { version: 1 }));
    store.add_projection(Box::new(Marks { version: 1 }));
    assert!(store.open_projections().unwrap(), "a DB with no version rebuilds everything");
    assert_eq!(counts(&fx.path), counts_before, "counts rebuilt from the log");
    assert_eq!(marks(&fx.path), marks_before, "marks rebuilt from the log");
    assert!(!store.open_projections().unwrap(), "every version is current after the build");
    assert!(store.projections_match_rebuild().unwrap());
}

#[test]
fn a_new_projection_is_built_from_the_old_log_before_the_next_write() {
    let (fx, mut store) = fixture();
    write_every_kind(&mut store);
    store.add_projection(Box::new(Counts { version: 1 }));
    store.append(NewEvent::new(samples::minimal().remove(4))).unwrap();
    let total: i64 = counts(&fx.path).iter().map(|(_, n)| n).sum();
    let events = i64::try_from(store.read(..).unwrap().len()).unwrap();
    // agent_paused deletes the agent_resumed row, so the sum is below the count.
    assert!(total > 0 && total <= events, "{total} of {events}");
    assert!(store.projections_match_rebuild().unwrap());
}

/// A binary without a projection appends events it does not project. Its
/// open forgets that projection's version, so the binary that has it
/// rebuilds it on its next open.
#[test]
fn a_binary_without_a_projection_makes_the_next_binary_with_it_rebuild() {
    let (fx, mut store) = fixture();
    store.add_projection(Box::new(Counts { version: 1 }));
    write_every_kind(&mut store);
    drop(store);

    let mut older = Store::open(&fx.path, fx.clock.clone()).unwrap();
    assert!(!older.open_projections().unwrap());
    older.append(NewEvent::new(samples::minimal().remove(4))).unwrap();
    drop(older);

    let mut newer = Store::open(&fx.path, fx.clock.clone()).unwrap();
    newer.add_projection(Box::new(Counts { version: 1 }));
    assert!(newer.open_projections().unwrap());
    assert!(newer.projections_match_rebuild().unwrap());
}

#[test]
fn an_empty_log_rebuilds_to_empty_tables() {
    let (fx, mut store) = fixture();
    store.add_projection(Box::new(Counts { version: 1 }));
    store.rebuild_projections().unwrap();
    assert_eq!(counts(&fx.path), vec![]);
    assert_eq!(fts_rows(&fx.path), 0);
    assert!(store.projections_match_rebuild().unwrap());
}
