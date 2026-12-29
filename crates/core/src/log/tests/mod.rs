//! Store behavior against a real SQLite file (`core/log.md`, "Tests").

mod app_event;
pub(super) mod samples;
mod wire;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rusqlite::{Connection, params};
use tempfile::TempDir;

use super::payloads::{AgentResumed, AlertCode, AlertRaised, AppCausation, PauseBy};
use super::*;
use crate::{FakeClock, Seq, Timestamp};

pub(super) struct Fixture {
    _dir: TempDir,
    pub path: PathBuf,
    pub clock: Arc<FakeClock>,
}

pub(super) fn fixture() -> (Fixture, Store) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.db");
    let clock = Arc::new(FakeClock::default());
    let store = Store::create(&path, "pm", clock.clone()).unwrap();
    (Fixture { _dir: dir, path, clock }, store)
}

fn resumed() -> NewEvent {
    NewEvent::new(EventKind::AgentResumed(AgentResumed { by: PauseBy::Operator }))
}

fn alert(text: &str) -> NewEvent {
    NewEvent::new(EventKind::AlertRaised(AlertRaised {
        code: AlertCode::Paused,
        text: text.into(),
    }))
}

fn count(path: &Path) -> i64 {
    let conn = Connection::open(path).unwrap();
    conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0)).unwrap()
}

/// Writes a raw row, as a later binary would.
fn raw_insert(path: &Path, kind: &str, v: u32, payload: &str) {
    let conn = Connection::open(path).unwrap();
    conn.execute(
        "INSERT INTO events (ts, kind, v, source, payload) VALUES (0, ?1, ?2, 'agentd', ?3)",
        params![kind, v, payload],
    )
    .unwrap();
}

#[test]
fn create_writes_the_agent_row_and_refuses_an_existing_db() {
    let (fx, store) = fixture();
    let agent = store.agent().unwrap();
    assert_eq!(
        agent,
        Agent { name: "pm".into(), epoch: 1, created_at: FakeClock::START, parent: None }
    );
    assert_eq!(store.path(), fx.path);
    drop(store);
    let err = Store::create(&fx.path, "pm", fx.clock.clone()).err().unwrap();
    assert_eq!(err.code(), "conflict");
}

#[test]
fn a_child_db_has_its_parent_and_a_db_from_before_parent_reads_as_an_agent() {
    let (fx, _) = fixture();
    let child = fx.path.with_file_name("child.db");
    let store = Store::create_child(&child, "pm/lead", "pm", fx.clock.clone()).unwrap();
    assert_eq!(store.agent().unwrap().parent.as_deref(), Some("pm"));
    assert_eq!(store.agent().unwrap().name, "pm/lead");
    // A log from before the `parent` migration: startup step 5 adds it, NULL.
    let old = fx.path.with_file_name("old.db");
    let conn = Connection::open(&old).unwrap();
    let before = schema::MIGRATIONS.len() - 1;
    for sql in &schema::MIGRATIONS[..before] {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", i64::try_from(before).unwrap()).unwrap();
    conn.execute("INSERT INTO agent (name, epoch, created_at) VALUES ('pm', 1, 0)", []).unwrap();
    drop(conn);
    let mut store = Store::open(&old, fx.clock.clone()).unwrap();
    store.migrate().unwrap();
    assert_eq!(store.agent().unwrap().parent, None);
}

#[test]
fn open_never_creates_a_db() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.db");
    let err = Store::open(&path, Arc::new(FakeClock::default())).err().unwrap();
    assert_eq!(err.code(), "not_found");
    assert!(err.hint().unwrap().contains("agentd init"));
    assert!(!path.exists());
}

/// `core/log.md`, "Blobs" rule 9: a DB from a newer binary is refused at
/// `open`, before any read or write. This binary would read an image body
/// as text, and its next compaction would delete the blob a later binary
/// needs.
#[test]
fn a_db_from_a_newer_schema_is_refused_at_open_with_both_versions() {
    let (fx, store) = fixture();
    drop(store);
    let newer = schema::version() + 1;
    let conn = Connection::open(&fx.path).unwrap();
    conn.pragma_update(None, "user_version", newer).unwrap();
    drop(conn);

    let err = Store::open(&fx.path, fx.clock.clone()).err().unwrap();
    assert_eq!(err.code(), "log_too_new");
    let msg = err.to_string();
    assert!(msg.contains(&format!("schema version {newer}")), "{msg}");
    assert!(msg.contains(&format!("this binary's {}", schema::version())), "{msg}");
    assert!(err.hint().unwrap().contains("newer agentd"));

    // One migration behind still opens: startup migrates it.
    let conn = Connection::open(&fx.path).unwrap();
    conn.pragma_update(None, "user_version", schema::version() - 1).unwrap();
    drop(conn);
    Store::open(&fx.path, fx.clock.clone()).unwrap();
}

// Only "no file at the path" is `not_found`: a caller that takes it for
// "no log" may delete the directory (agentd/replication.md).
#[test]
fn open_of_a_db_that_is_there_but_unreadable_is_never_not_found() {
    use std::os::unix::fs::PermissionsExt as _;
    let (fx, store) = fixture();
    drop(store);
    let clock: Arc<dyn crate::Clock> = fx.clock.clone();
    let garbage = fx.path.with_file_name("garbage.db");
    std::fs::write(&garbage, b"not a sqlite file, not at all, no").unwrap();
    assert_eq!(Store::open(&garbage, clock.clone()).err().unwrap().code(), "db_corrupt");
    let dir = fx.path.parent().unwrap();
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o600)).unwrap();
    let err = Store::open(&fx.path, clock).err();
    let root = std::fs::metadata(&fx.path).is_ok(); // root searches any directory
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    if !root {
        assert_eq!(err.unwrap().code(), "error");
    }
}

#[test]
fn a_reopened_store_passes_the_startup_checks_and_reads_the_log() {
    let (fx, mut store) = fixture();
    let seq = store.append(resumed()).unwrap();
    drop(store);
    let mut store = Store::open(&fx.path, fx.clock.clone()).unwrap();
    store.check_integrity().unwrap();
    store.check_versions().unwrap();
    store.migrate().unwrap();
    assert_eq!(store.last().unwrap().unwrap().seq, seq);
    store.checkpoint().unwrap();
}

#[test]
fn appends_get_increasing_seqs_and_the_clock_time() {
    let (fx, mut store) = fixture();
    assert_eq!(store.last().unwrap(), None);
    let a = store.append(alert("a")).unwrap();
    fx.clock.advance(Duration::from_secs(5));
    let seqs = store.append_all(vec![alert("b"), alert("c")]).unwrap();
    // Clocks can move backwards; seq still orders (invariant 3).
    fx.clock.set(Timestamp(0));
    let d = store.append(alert("d")).unwrap();
    assert!(a < seqs[0] && seqs[0] < seqs[1] && seqs[1] < d);

    let all = store.read(..).unwrap();
    let ts: Vec<i64> = all.iter().map(|e| e.ts.as_millis()).collect();
    let start = FakeClock::START.as_millis();
    assert_eq!(ts, [start, start + 5_000, start + 5_000, 0]);
    assert!(all.iter().all(|e| e.source == Source::agentd() && e.step_id.is_none()));
    assert_eq!(
        store.tail(seqs[0]).unwrap().iter().map(|e| e.seq).collect::<Vec<_>>(),
        [seqs[1], d]
    );
    assert_eq!(store.read(a..seqs[1]).unwrap().len(), 2);
    assert_eq!(store.read(seqs[0]..=seqs[0]).unwrap()[0].seq, seqs[0]);
    assert_eq!(store.read(Seq(1000)..).unwrap(), vec![]);
}

#[test]
fn a_step_started_opens_its_step_and_later_events_join_it() {
    let (_fx, mut store) = fixture();
    store.append(resumed()).unwrap();
    let step = store.append(resumed().step(StepLink::This)).unwrap();
    let src = Source::new("compaction:1");
    let inner = store.append(alert("x").step(StepLink::Of(step)).source(src.clone())).unwrap();
    let events = store.read(step..).unwrap();
    assert_eq!(events[0].step_id, Some(step));
    assert_eq!((events[1].seq, events[1].step_id), (inner, Some(step)));
    assert_eq!(events[1].source, src);
}

#[test]
fn a_step_id_must_name_a_real_event() {
    let (fx, mut store) = fixture();
    let err = store.append_all(vec![alert("ok"), alert("x").step(StepLink::Of(Seq(99)))]);
    assert_eq!(err.unwrap_err().code(), "error");
    assert_eq!(count(&fx.path), 0, "the whole transaction rolls back");
}

struct Mirror;

impl Projection for Mirror {
    fn name(&self) -> &'static str {
        "mirror"
    }

    fn version(&self) -> u32 {
        1
    }

    fn tables(&self) -> &'static [&'static str] {
        &["mirror"]
    }

    fn schema(&self) -> &'static str {
        "CREATE TABLE mirror (seq INTEGER, text TEXT)"
    }

    fn apply(&self, db: &Connection, event: &Event) -> Result<()> {
        if let EventKind::AlertRaised(a) = &event.kind {
            if a.text == "fail" {
                return Err(LogError::Storage { detail: "projection refused".into() });
            }
            db.execute(
                "INSERT INTO mirror (seq, text) VALUES (?1, ?2)",
                params![i64::try_from(event.seq.get()).unwrap(), a.text],
            )?;
        }
        Ok(())
    }
}

#[test]
fn projections_commit_with_their_events_or_not_at_all() {
    let (fx, mut store) = fixture();
    store.add_projection(Box::new(Mirror));
    let seqs = store.append_all(vec![alert("a"), resumed(), alert("b")]).unwrap();
    let err = store.append_all(vec![alert("c"), alert("fail")]).unwrap_err();
    assert!(err.to_string().contains("projection refused"));

    let conn = Connection::open(&fx.path).unwrap();
    let rows: Vec<(i64, String)> = conn
        .prepare("SELECT seq, text FROM mirror ORDER BY seq")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let want = [(seqs[0], "a"), (seqs[2], "b")];
    let want: Vec<(i64, String)> =
        want.iter().map(|(s, t)| (i64::try_from(s.get()).unwrap(), (*t).to_string())).collect();
    assert_eq!(rows, want);
    assert_eq!(count(&fx.path), 3);
}

#[test]
fn every_event_in_a_transaction_shares_its_time() {
    let (fx, mut store) = fixture();
    let now = store
        .transaction(|tx| {
            tx.append(alert("a"))?;
            fx.clock.advance(Duration::from_secs(1));
            tx.append(alert("b"))?;
            Ok(tx.now())
        })
        .unwrap();
    assert!(store.read(..).unwrap().iter().all(|e| e.ts == now));
}

/// core/log.md: a log with a (kind, v) the binary does not know exits 6
/// before it appends any event.
#[test]
fn an_unknown_kind_or_version_fails_check_versions_before_any_append() {
    let (fx, mut store) = fixture();
    store.append(resumed()).unwrap();
    drop(store);
    raw_insert(&fx.path, "agent_resumed", 2, r#"{"by":"operator","why":"x"}"#);
    raw_insert(&fx.path, "from_the_future", 1, "{}");
    let before = count(&fx.path);

    let store = Store::open(&fx.path, fx.clock.clone()).unwrap();
    store.check_integrity().unwrap();
    let err = store.check_versions().unwrap_err();
    assert_eq!(err.code(), "log_too_new");
    let msg = err.to_string();
    assert!(msg.contains("(agent_resumed, v2)") && msg.contains("(from_the_future, v1)"), "{msg}");
    assert!(err.hint().unwrap().contains("newer agentd"));
    assert_eq!(store.read(..).unwrap_err().code(), "log_too_new");
    assert_eq!(count(&fx.path), before, "nothing appended");
}

#[test]
fn a_known_kind_with_a_bad_payload_reads_as_corrupt() {
    let (fx, store) = fixture();
    raw_insert(&fx.path, "agent_resumed", 1, r#"{"by":"nobody"}"#);
    store.check_versions().unwrap();
    let err = store.read(..).unwrap_err();
    assert_eq!(err.code(), "db_corrupt");
    assert!(err.to_string().contains("event 1"), "{err}");
}

/// core/log.md, "Schema rollout": a log a later release wrote reads here,
/// with and without `app_event`'s optional fields, and `check_versions`
/// accepts it. Writing it is `tests::app_event`.
#[test]
fn an_app_event_v1_row_decodes_with_and_without_optional_fields() {
    let (fx, store) = fixture();
    raw_insert(
        &fx.path,
        "app_event",
        1,
        r#"{"app": "shop", "app_version": "1.4.0", "event_type": "release.verified",
            "thread": "t-42", "causation": {"from": "42", "depth": 1}, "data": {"ok": true}}"#,
    );
    raw_insert(
        &fx.path,
        "app_event",
        1,
        r#"{"app": "shop", "app_version": "1.4.0", "event_type": "release.rolled_back",
            "data": {"ok": false}}"#,
    );
    store.check_versions().unwrap();

    let read = store.read(..).unwrap();
    let EventKind::AppEvent(full) = &read[0].kind else {
        unreachable!("app_event decodes as AppEvent")
    };
    assert_eq!(
        (full.app.as_str(), full.app_version.as_str(), full.event_type.as_str()),
        ("shop", "1.4.0", "release.verified")
    );
    assert_eq!(full.thread.as_deref(), Some("t-42"));
    assert_eq!(full.causation, Some(AppCausation { from: Some("42".into()), depth: 1 }));
    assert_eq!((full.data["ok"].as_bool(), read[0].kind.version()), (Some(true), 1));

    let EventKind::AppEvent(minimal) = &read[1].kind else {
        unreachable!("app_event decodes as AppEvent")
    };
    assert_eq!((minimal.thread.as_deref(), &minimal.causation), (None, &None));
    assert_eq!(minimal.data["ok"].as_bool(), Some(false));
}

#[test]
fn upcast_accepts_app_event_v1_and_refuses_v2() {
    // v 1 is the version this release reads; a v 2 would need its own release.
    assert!(can_read("app_event", 1));
    assert!(!can_read("app_event", 2));
    let v1 = r#"{"app": "shop", "app_version": "2.0.0", "event_type": "x", "data": {}}"#;
    assert!(matches!(upcast("app_event", 1, v1), Ok(EventKind::AppEvent(_))));
    assert!(matches!(upcast("app_event", 2, v1), Err(UpcastError::Unknown { .. })));
}

#[test]
fn a_missing_agent_row_is_corrupt() {
    let (fx, store) = fixture();
    Connection::open(&fx.path).unwrap().execute("DELETE FROM agent", []).unwrap();
    assert_eq!(store.agent().unwrap_err().code(), "db_corrupt");
}

/// core/log.md: a DB file with a corrupt page exits 7 before it appends
/// any event.
#[test]
fn a_corrupt_page_fails_check_integrity() {
    let (fx, mut store) = fixture();
    let big = "x".repeat(2_000);
    store.append_all((0..200).map(|_| alert(&big)).collect()).unwrap();
    drop(store); // the last connection checkpoints the WAL into the file

    let mut bytes = std::fs::read(&fx.path).unwrap();
    assert!(bytes.len() > 64 * 4096, "{}", bytes.len());
    // Overwrite pages 3.. with garbage; page 1 (the header) stays intact.
    for b in &mut bytes[2 * 4096..] {
        *b = 0xA5;
    }
    std::fs::write(&fx.path, &bytes).unwrap();

    let result = Store::open(&fx.path, fx.clock.clone()).and_then(|s| s.check_integrity());
    let err = result.unwrap_err();
    assert_eq!(err.code(), "db_corrupt", "{err}");
    assert!(err.hint().unwrap().contains("restore"));
}

#[test]
fn a_file_that_is_not_a_db_is_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.db");
    std::fs::write(&path, vec![0x42; 8192]).unwrap();
    let result =
        Store::open(&path, Arc::new(FakeClock::default())).and_then(|s| s.check_integrity());
    assert_eq!(result.unwrap_err().code(), "db_corrupt");
}
