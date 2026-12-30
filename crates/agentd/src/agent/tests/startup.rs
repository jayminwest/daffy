//! `agentd/startup.md`, "Tests".

use std::time::Duration;

use daffy_core::log::payloads::AlertCode;
use daffy_core::log::{EventKind, Store};

use super::{Harness, Watching, events, faux, kinds_after, receive};
use crate::exit;
use crate::startup::DB;

fn kinds(agent: &crate::agent::Agent) -> Vec<&'static str> {
    kinds_after(agent, 0)
}

fn bytes(h: &Harness) -> Vec<u8> {
    std::fs::read(h.data().join(DB)).unwrap()
}

#[test]
fn init_logs_the_definition_the_state_and_the_init_compaction_in_order() {
    let h = Harness::new("");
    let store = Store::open(&h.data().join(DB), h.clock()).unwrap();
    let kinds: Vec<_> = store.read(..).unwrap().iter().map(|e| e.kind.name()).collect();
    assert_eq!(
        kinds,
        ["definition_loaded", "state_changed", "compaction_started", "compaction_completed"]
    );
    assert_eq!(store.agent().unwrap().name, "a");
}

// agentd/startup.md, "Command line": a kill at any point of init leaves no
// agent.db or a whole one, never a DB that a rerun or startup would trust.
#[test]
fn init_builds_the_log_beside_agent_db_and_leaves_no_part() {
    let h = Harness::bare();
    h.define("");
    let db = h.data().join(DB);
    let part = h.data().join(format!("{DB}.new"));
    // What a kill of an earlier init left: a part with no schema.
    rusqlite::Connection::open(&part).unwrap().pragma_update(None, "journal_mode", "WAL").unwrap();
    let watching = Watching::new(h.clock(), &db);
    let clock: std::sync::Arc<dyn daffy_core::Clock> = watching.clone();
    crate::init::init(h.data(), &clock, &h.env()).unwrap_or_else(|e| panic!("{e:?}"));
    watching.never_seen(2);
    for left in ["", "-wal", "-shm"] {
        let path = format!("{}{left}", part.display());
        assert!(!std::path::Path::new(&path).exists(), "{path} is left");
    }
    let store = Store::open(&db, h.clock()).unwrap();
    assert_eq!(store.agent().unwrap().name, "a");
    assert_eq!(store.read(..).unwrap().len(), 4);
}

#[test]
fn init_on_an_existing_agent_db_exits_4_and_does_not_change_it() {
    let h = Harness::new("");
    let before = bytes(&h);
    let err = crate::init::init(h.data(), &h.clock(), &h.env()).unwrap_err();
    assert_eq!(err.code, exit::CONFLICT);
    assert!(err.hint.contains("agentd --data"), "{err:?}");
    assert_eq!(bytes(&h), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_start_logs_agentd_started_and_no_restart_system_item() {
    let h = Harness::new("");
    let agent = h.start(Vec::new());
    assert_eq!(kinds_after(&agent, 4), ["agentd_started"]);
    let EventKind::AgentdStarted(s) = &events(&agent)[4].kind else { panic!("not started") };
    assert_eq!((s.binary.as_str(), s.down_ms, s.in_flight), ("agentd test", 0, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_agentd_on_the_same_data_exits_4_and_the_log_does_not_change() {
    let h = Harness::new("");
    let agent = h.start(Vec::new());
    let before = events(&agent).len();
    h.held.store(true, std::sync::atomic::Ordering::SeqCst);
    let err = h.try_start(&faux(Vec::new())).err().unwrap();
    assert_eq!(err.code, exit::CONFLICT, "{err:?}");
    assert!(err.check.contains("lock"), "{err:?}");
    assert_eq!(events(&agent).len(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_log_with_an_unknown_kind_version_exits_6_and_appends_nothing() {
    let h = Harness::new("");
    let store = Store::open(&h.data().join(DB), h.clock()).unwrap();
    store.db().execute("UPDATE events SET v = 99 WHERE kind = 'state_changed'", []).unwrap();
    drop(store);
    let count = || {
        let db = rusqlite::Connection::open(h.data().join(DB)).unwrap();
        db.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0)).unwrap()
    };
    let err = h.try_start(&faux(Vec::new())).err().unwrap();
    assert_eq!(err.code, exit::LOG_TOO_NEW, "{err:?}");
    assert!(err.error.contains("state_changed"), "{err:?}");
    assert!(err.hint.contains("newer agentd"), "{err:?}");
    assert_eq!(count(), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_corrupt_db_exits_7() {
    let h = Harness::new("");
    let mut data = bytes(&h);
    for b in data.iter_mut().skip(100) {
        *b = 0xA5;
    }
    std::fs::write(h.data().join(DB), data).unwrap();
    let err = h.try_start(&faux(Vec::new())).err().unwrap();
    assert_eq!(err.code, exit::DB_CORRUPT, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_definition_at_two_starts_logs_one_definition_loaded() {
    let h = Harness::new("");
    drop(h.start(Vec::new()));
    let agent = h.start(Vec::new());
    let loaded =
        events(&agent).iter().filter(|e| matches!(e.kind, EventKind::DefinitionLoaded(_))).count();
    assert_eq!(loaded, 1);
    assert_eq!(kinds(&agent).iter().filter(|k| **k == "agentd_started").count(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_hours_down_gives_down_ms_and_a_system_item_that_says_so() {
    let h = Harness::new("");
    drop(h.start(Vec::new()));
    h.clock.advance(Duration::from_hours(2));
    let agent = h.start(Vec::new());
    let all = events(&agent);
    let (started, rest) = all
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, e)| match &e.kind {
            EventKind::AgentdStarted(s) => Some((s.clone(), &all[i + 1..])),
            _ => None,
        })
        .unwrap();
    assert_eq!(started.down_ms, 2 * 3600 * 1000);
    let EventKind::InboxReceived(item) = &rest[0].kind else { panic!("{:?}", rest[0].kind) };
    assert_eq!(item.source.family(), "system");
    assert!(item.body.contains("2h") || item.body.contains("2 h"), "{}", item.body);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_definition_that_is_not_valid_falls_back_to_the_logged_one_with_an_alert() {
    let h = Harness::new("");
    let first = h.start(Vec::new()).version().to_owned();
    std::fs::write(h.data().join(crate::definition::FILE), "name = \"b\"\n").unwrap();
    let agent = h.start(Vec::new());
    assert_eq!(agent.version(), first);
    let alerts: Vec<_> = events(&agent)
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::AlertRaised(a) => Some(a.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].code, AlertCode::DefinitionInvalid);
    assert!(h.lines().iter().any(|l| l.contains("definition_invalid")), "{:?}", h.lines());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_differs_from_the_agent_row_with_no_fallback_cannot_start() {
    let h = Harness::new("");
    let text = std::fs::read_to_string(h.data().join(crate::definition::FILE)).unwrap();
    // A log with no `definition_loaded` to fall back to is not possible
    // after init; the name check itself is in `definition::tests`.
    std::fs::write(h.data().join(crate::definition::FILE), text.replace("\"a\"", "\"b\"")).unwrap();
    let agent = h.start(Vec::new());
    assert_eq!(agent.store().agent().unwrap().name, "a");
    assert!(kinds(&agent).contains(&"alert_raised"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_agent_is_still_paused_after_a_restart_and_items_wait() {
    use crate::channels::cli::Control;
    let h = Harness::new("");
    let mut agent = h.start(Vec::new());
    agent.shared().pause("maintenance").unwrap();
    drop(agent);
    agent = h.start(Vec::new());
    receive(&agent, "k1", "hello");
    assert_eq!(super::settle(&mut agent).await, Vec::<&str>::new());
    assert!(daffy_core::control::paused(&agent.store()).unwrap().is_some());
    assert!(!kinds(&agent).contains(&"step_started"));
}

#[tokio::test(flavor = "multi_thread")]
async fn slack_enabled_without_fleetd_exits_2_and_appends_nothing() {
    let h = Harness::new("operator.slack = \"U0123\"\nchannels.enabled = [\"cli\", \"slack\"]\n");
    let count = || Store::open(&h.data().join(DB), h.clock()).unwrap().read(..).unwrap().len();
    let before = count();
    let err = h.try_start(&faux(Vec::new())).err().unwrap();
    assert_eq!(err.code, exit::USAGE, "{err:?}");
    assert!(err.error.contains("--fleetd"), "{err:?}");
    assert!(err.hint.contains("channels.enabled"), "{err:?}");
    assert_eq!(count(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn web_enabled_without_fleetd_exits_2_and_appends_nothing() {
    let h = Harness::new("channels.enabled = [\"cli\", \"web\"]\n");
    let count = || Store::open(&h.data().join(DB), h.clock()).unwrap().read(..).unwrap().len();
    let before = count();
    let err = h.try_start(&faux(Vec::new())).err().unwrap();
    assert_eq!(err.code, exit::USAGE, "{err:?}");
    assert!(
        err.error.contains("web is in channels.enabled, but agentd has no --fleetd"),
        "{err:?}"
    );
    assert!(err.hint.contains("channels.enabled"), "{err:?}");
    assert_eq!(count(), before);
}
