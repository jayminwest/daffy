use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::log::Lock;
use crate::{Clock, FakeClock, Seq};

fn open(dir: &std::path::Path, clock: &Arc<FakeClock>) -> FleetDb {
    let clock: Arc<dyn Clock> = clock.clone();
    FleetDb::open(&dir.join(DB), clock).unwrap()
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Noted {
    text: String,
}

impl FleetKind for Noted {
    const KIND: &'static str = "noted";
    const V: u32 = 1;
}

const NOTES: Schema = Schema {
    feature: "notes",
    migrations: &["CREATE TABLE notes (id INTEGER PRIMARY KEY, text TEXT NOT NULL)"],
};

const MORE: Schema = Schema {
    feature: "notes",
    migrations: &[
        "CREATE TABLE notes (id INTEGER PRIMARY KEY, text TEXT NOT NULL)",
        "ALTER TABLE notes ADD COLUMN by TEXT",
    ],
};

#[test]
fn a_new_db_is_made_with_mode_0600_and_the_base_tables() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(dir.path(), &Arc::default());
    db.check_integrity().unwrap();
    db.migrate(&[BASE]).unwrap();
    let mode = std::fs::metadata(dir.path().join(DB)).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let (kill, budget): (i64, Option<i64>) = db
        .db()
        .query_row("SELECT kill_switch, fleet_budget FROM fleet_state", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((kill, budget), (0, None));
    for table in ["fleet_events", "holds", "commands"] {
        let n: i64 =
            db.db().query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "{table}");
    }
}

#[test]
fn migrate_counts_per_feature_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::default();
    let mut db = open(dir.path(), &clock);
    db.migrate(&[BASE]).unwrap();
    // A later binary adds a feature, in any position, and a migration to it.
    db.migrate(&[NOTES, BASE]).unwrap();
    db.migrate(&[BASE, NOTES]).unwrap();
    db.migrate(&[BASE, MORE]).unwrap();
    db.db().execute("INSERT INTO notes (text, by) VALUES ('a', 'b')", []).unwrap();
    // An older binary that knows one migration leaves the newer schema alone.
    db.migrate(&[BASE, NOTES]).unwrap();
    let applied: i64 = db
        .db()
        .query_row("SELECT applied FROM fleet_schema WHERE feature = 'notes'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(applied, 2);
    // fleet_state keeps exactly one row: BASE ran once.
    let rows: i64 =
        db.db().query_row("SELECT COUNT(*) FROM fleet_state", [], |r| r.get(0)).unwrap();
    assert_eq!(rows, 1);
}

#[test]
fn a_failed_migration_leaves_the_old_schema() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(dir.path(), &Arc::default());
    db.migrate(&[BASE]).unwrap();
    let bad = Schema { feature: "bad", migrations: &["CREATE TABLE ok (a); CREATE TABLE ok (b)"] };
    assert_eq!(db.migrate(&[BASE, bad]).unwrap_err().code(), "error");
    let n: i64 = db
        .db()
        .query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = 'ok'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
}

#[test]
fn the_base_schema_only_adds() {
    assert_eq!(BASE.non_additive(), None);
    let drop = Schema { feature: "x", migrations: &["CREATE TABLE a (b); DROP TABLE a"] };
    assert_eq!(drop.non_additive(), Some((1, "DROP TABLE a")));
}

#[test]
fn events_append_in_order_with_actor_agent_and_typed_payload() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let mut db = open(dir.path(), &clock);
    db.migrate(&[BASE]).unwrap();
    assert_eq!(db.last_event().unwrap(), None);
    let started = FleetdStarted { binary: "fleetd 0.0.0".into(), down_ms: 0 };
    let first = db.append(&Actor::Fleetd, None, &started).unwrap();
    clock.advance(Duration::from_secs(1));
    let pm = AgentName::parse("pm").unwrap();
    let second = db
        .transaction(|tx| {
            tx.db()
                .execute("INSERT INTO holds (agent, since, reason) VALUES ('pm', 1, 'r')", [])?;
            tx.append(&Actor::Agent(pm.clone()), Some("pm"), &Noted { text: "hi".into() })
        })
        .unwrap();
    assert!(second > first);
    let rows = db.events(Seq(0), 10).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].kind, "fleetd_started");
    assert_eq!(rows[0].actor, "fleetd");
    assert_eq!(rows[0].payload::<FleetdStarted>().unwrap(), Some(started));
    assert_eq!(rows[0].payload::<Noted>().unwrap(), None);
    assert_eq!(rows[1].actor, "agent:pm");
    assert_eq!(rows[1].agent.as_deref(), Some("pm"));
    assert_eq!(rows[1].ts, crate::Timestamp(FakeClock::START.as_millis() + 1_000));
    assert_eq!(rows[1].payload::<Noted>().unwrap(), Some(Noted { text: "hi".into() }));
    assert_eq!(db.events(first, 10).unwrap().len(), 1);
    assert_eq!(db.last_event().unwrap().map(|e| e.seq), Some(second));
    assert_eq!(Actor::Operator.to_string(), "operator");
}

#[test]
fn newest_pages_back_from_the_last_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(dir.path(), &Arc::new(FakeClock::default()));
    db.migrate(&[BASE]).unwrap();
    let note = |text: &str| Noted { text: text.into() };
    let first = db.append(&Actor::Fleetd, None, &note("a")).unwrap();
    let second = db.append(&Actor::Fleetd, None, &note("b")).unwrap();
    let seqs = |rows: Vec<FleetEvent>| rows.into_iter().map(|e| e.seq).collect::<Vec<_>>();
    assert_eq!(seqs(db.newest(None, 10).unwrap()), [second, first], "newest first");
    assert_eq!(seqs(db.newest(Some(second), 10).unwrap()), [first]);
    assert_eq!(seqs(db.newest(None, 1).unwrap()), [second]);
}

#[test]
fn a_failed_transaction_writes_no_event() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = open(dir.path(), &Arc::default());
    db.migrate(&[BASE]).unwrap();
    let err = db
        .transaction(|tx| {
            tx.append(&Actor::Operator, None, &Noted { text: "x".into() })?;
            Err::<(), _>(FleetError::Storage { detail: "no".into() })
        })
        .unwrap_err();
    assert_eq!(err.code(), "error");
    assert_eq!(db.events(Seq(0), 10).unwrap(), vec![]);
}

#[test]
fn a_file_that_is_not_a_db_is_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DB);
    std::fs::write(&path, vec![7u8; 8192]).unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let err = FleetDb::open(&path, clock.clone())
        .and_then(|db| db.check_integrity().map(|()| db))
        .err()
        .unwrap();
    assert_eq!(err.code(), "db_corrupt", "{err}");
    assert!(err.hint().unwrap().contains("restore fleet.db"));
}

#[test]
fn a_storage_failure_has_a_hint_on_every_path() {
    use crate::fleet::procedures::ProcedureError;
    let storage = || FleetError::Storage { detail: "disk I/O error".into() };
    let hint = storage().hint().unwrap();
    assert!(hint.contains("journalctl -u fleetd"), "{hint}");
    let run = crate::procedure::runs::RunError::from(storage());
    assert_eq!(run.hint(), Some(hint));
    for e in [ProcedureError::Run(run), ProcedureError::Fleet(storage())] {
        assert_eq!((e.code(), e.hint().as_deref()), ("error", Some(hint)));
    }
}

#[test]
fn the_lock_names_fleetd() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOCK);
    let _held = Lock::acquire(&path).unwrap();
    let err = FleetError::from(Lock::acquire(&path).unwrap_err());
    assert_eq!(err.code(), "conflict");
    assert!(err.to_string().contains("another fleetd"), "{err}");
    assert_eq!(err.hint(), Some("stop the other fleetd first"));
}

#[test]
fn the_caller_is_the_one_source_vm_value() {
    let one = |v: &'static [u8]| caller(std::iter::once(v));
    assert_eq!(one(b"pm").unwrap().as_str(), "pm");
    assert_eq!(one(b" build-bot-2 ").unwrap().to_string(), "build-bot-2");
    assert_eq!(caller(std::iter::empty()).unwrap_err(), CallerError::NoCaller);
    assert_eq!(one(b"").unwrap_err().code(), "no_caller");
    assert_eq!(one(b"  ").unwrap_err().code(), "no_caller");
    assert_eq!(one(b"\xff").unwrap_err().code(), "no_caller");
    let two = [b"a".as_slice(), b"b".as_slice()];
    assert_eq!(caller(two.into_iter()).unwrap_err().code(), "no_caller");
    for bad in [b"PM".as_slice(), b"pm.box", b"../etc", b"a b"] {
        let err = one(bad).unwrap_err();
        assert_eq!(err.code(), "not_found", "{err}");
    }
}

#[test]
fn an_agent_name_round_trips_as_a_string() {
    let name: AgentName = serde_json::from_str("\"pm\"").unwrap();
    assert_eq!(serde_json::to_string(&name).unwrap(), "\"pm\"");
    assert!(serde_json::from_str::<AgentName>("\"Pm\"").is_err());
}

#[test]
fn an_agent_name_and_a_definition_name_follow_one_rule() {
    let def = |name: &str| {
        let text = format!(
            "name = {name:?}\nidentity = \"i\"\nmodel = \"m\"\n[provider]\nupstream = \"anthropic\"\n[operator]\naddress = \"cli\"\n"
        );
        crate::definition::parse(&text).is_ok()
    };
    for name in ["pm", "build-bot-2", "-", "PM", "pm 1", "pm_1", "pé", ""] {
        assert_eq!(AgentName::is_valid(name), AgentName::parse(name).is_ok(), "{name:?}");
        assert_eq!(AgentName::is_valid(name), def(name), "{name:?}");
    }
}
