//! `app_event` v1 written and read (`core/log.md`, "Schema rollout" and
//! "App events"): the release before this one read, upcast and indexed it;
//! this release writes it too. These tests prove that a write appends, hashes,
//! indexes and reads back the same, that the reader of the earlier release
//! reads every row this release writes, that a later release's fields do not
//! stop a read, and that `logline` and `search` see the app's own fields.

use serde_json::{Value, json};

use super::{fixture, raw_insert};
use crate::control::WireEvent;
use crate::log::payloads::{AppCausation, AppEvent};
use crate::log::{Event, EventKind, NewEvent, Row, Source, Store, UpcastError, can_read, upcast};
use crate::timefmt::Zone;
use crate::{FakeClock, Seq};

/// One app event with every field set: `shop`'s release check.
fn release_verified(thread: Option<&str>) -> EventKind {
    EventKind::AppEvent(AppEvent {
        app: "shop".into(),
        app_version: "2.1.0".into(),
        event_type: "release.verified".into(),
        thread: thread.map(Into::into),
        causation: Some(AppCausation { from: Some("42".into()), depth: 2 }),
        data: json!({
            "release": "r-7",
            "checks": ["unit", "e2e"],
            "stats": {"files": 12, "ok": true},
            "note": "the checkout flow passed",
        }),
    })
}

/// A minimal app event: the required fields only.
fn page_viewed() -> EventKind {
    EventKind::AppEvent(AppEvent {
        app: "crm".into(),
        app_version: "0.9.0".into(),
        event_type: "page.viewed".into(),
        thread: None,
        causation: None,
        data: json!({"path": "/deals/7"}),
    })
}

#[test]
fn a_written_app_event_appends_hashes_and_reads_back_identically() {
    let (fx, mut store) = fixture();
    let kind = release_verified(Some("t-42"));
    let seq = store.append(NewEvent::new(kind.clone())).unwrap();
    let want = Event { seq, ts: FakeClock::START, kind, source: Source::agentd(), step_id: None };
    assert_eq!(store.read(..).unwrap(), vec![want.clone()]);
    assert_eq!(store.last().unwrap(), Some(want.clone()));
    store.check_integrity().unwrap();
    store.check_versions().unwrap();

    // The replication hash chain: a row's hash covers its stored bytes, so a
    // push resumes from it, and a later append does not change it.
    let row = store.row(seq).unwrap().unwrap();
    assert_eq!(row.event().unwrap(), want);
    let hash = row.hash();
    assert_ne!(hash, Row::none_hash());
    store.append(NewEvent::new(page_viewed())).unwrap();
    assert_eq!(store.row(seq).unwrap().unwrap().hash(), hash);

    // A reopen reads the same row and the same hash from the file.
    drop(store);
    let store = Store::open(&fx.path, fx.clock.clone()).unwrap();
    let row = store.row(seq).unwrap().unwrap();
    assert_eq!((row.kind.as_str(), row.v), ("app_event", 1));
    assert_eq!(row.hash(), hash);
    assert_eq!(row.event().unwrap(), want);
}

#[test]
fn a_minimal_app_event_leaves_the_optional_fields_out_of_the_payload() {
    let (_fx, mut store) = fixture();
    let kind = page_viewed();
    let seq = store.append(NewEvent::new(kind.clone())).unwrap();
    let payload: Value = serde_json::from_str(&store.row(seq).unwrap().unwrap().payload).unwrap();
    assert_eq!(
        payload,
        json!({
            "app": "crm",
            "app_version": "0.9.0",
            "event_type": "page.viewed",
            "data": {"path": "/deals/7"},
        })
    );
    assert_eq!(store.read(..).unwrap()[0].kind, kind);
}

/// core/log.md, "Schema rollout": release N, the binary that only reads
/// `app_event` v1, reads every row this release writes. A v1 payload needs no
/// upcast step, so `upcast` is that reader's path.
#[test]
fn the_reader_release_reads_every_row_this_release_writes() {
    let (_fx, mut store) = fixture();
    let kind = release_verified(Some("t-42"));
    let seq = store.append(NewEvent::new(kind.clone())).unwrap();
    let row = store.row(seq).unwrap().unwrap();
    assert_eq!((row.kind.as_str(), row.v), ("app_event", 1));
    assert!(can_read("app_event", 1));
    assert_eq!(upcast("app_event", 1, &row.payload).unwrap(), kind);
}

/// An app's `data` is its own schema, so a field this binary never heard of
/// reads back unchanged; a top-level field it does not know is ignored. A
/// payload whose schema changes takes a new `v`, which this binary refuses.
#[test]
fn a_later_release_row_still_reads_and_a_newer_version_is_refused() {
    let (fx, store) = fixture();
    let future = json!({
        "app": "shop",
        "app_version": "3.0.0",
        "event_type": "release.verified",
        "data": {"future": {"nested": [1, 2, {"x": "y"}]}},
        "written_by": "shop 3.0.0",
    })
    .to_string();
    raw_insert(&fx.path, "app_event", 1, &future);
    store.check_versions().unwrap();
    let read = store.read(..).unwrap();
    let EventKind::AppEvent(e) = &read[0].kind else {
        unreachable!("app_event decodes as AppEvent")
    };
    assert_eq!(e.data, json!({"future": {"nested": [1, 2, {"x": "y"}]}}));
    assert_eq!(read[0].kind.version(), 1);

    // A v2 row is a release this binary does not know: exit 6, nothing read.
    raw_insert(&fx.path, "app_event", 2, &future);
    assert!(!can_read("app_event", 2));
    assert!(matches!(upcast("app_event", 2, &future), Err(UpcastError::Unknown { .. })));
    let err = store.check_versions().unwrap_err();
    assert_eq!(err.code(), "log_too_new");
    assert!(err.to_string().contains("(app_event, v2)"), "{err}");
    assert_eq!(store.read(..).unwrap_err().code(), "log_too_new");
}

#[test]
fn logline_and_search_see_the_apps_own_fields() {
    let (_fx, mut store) = fixture();
    let first = store.append(NewEvent::new(release_verified(Some("t-42")))).unwrap();
    let second = store.append(NewEvent::new(page_viewed())).unwrap();

    let read = store.read(..).unwrap();
    let line = WireEvent::of(&read[0]).line(&Zone::utc());
    assert!(line.contains("shop 2.1.0 release.verified, thread t-42"), "{line}");
    let line = WireEvent::of(&read[1]).line(&Zone::utc());
    assert!(line.contains("crm 0.9.0 page.viewed"), "{line}");
    assert!(!line.contains("thread"), "{line}");

    // The append transaction indexed both events.
    let indexed: i64 =
        store.db().query_row("SELECT COUNT(*) FROM events_fts", [], |r| r.get(0)).unwrap();
    assert_eq!(indexed, 2);

    for query in ["shop", "2.1.0", "release.verified", "checkout", "unit", "r-7"] {
        let hits: Vec<Seq> = store.search(query, 10).unwrap().iter().map(|e| e.seq).collect();
        assert_eq!(hits, [first], "{query}: {hits:?}");
    }
    let hits: Vec<Seq> = store.search("page.viewed", 10).unwrap().iter().map(|e| e.seq).collect();
    assert_eq!(hits, [second]);
    let hits: Vec<Seq> = store.search("t-42", 10).unwrap().iter().map(|e| e.seq).collect();
    assert_eq!(hits, [first]);
    // A number or a key name in `data` is not text in the index.
    assert_eq!(store.search("12", 10).unwrap(), vec![]);
    assert_eq!(store.search("stats", 10).unwrap(), vec![]);
}
