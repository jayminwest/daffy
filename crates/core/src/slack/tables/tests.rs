use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::fleet::{BASE, DB, FleetDb};
use crate::{Clock, FakeClock};

fn db(dir: &std::path::Path, clock: &Arc<FakeClock>) -> FleetDb {
    let clock: Arc<dyn Clock> = clock.clone();
    let mut db = FleetDb::open(&dir.join(DB), clock).unwrap();
    db.migrate(&[BASE, SCHEMA]).unwrap();
    db
}

fn new_app(agent: &str) -> App {
    App {
        agent: agent.into(),
        app_id: format!("A-{agent}"),
        client_id: format!("cid-{agent}"),
        client_secret: "cs".into(),
        signing_secret: "ss".into(),
        bot_user_id: None,
        installed_by: None,
        state: AppState::Created,
    }
}

fn msg(text: &str, extra: Value) -> Value {
    let mut m = json!({"type": "message", "channel": "C1", "channel_type": "channel",
                       "user": "UP", "text": text, "ts": "1712.1"});
    let Value::Object(extra) = extra else { unreachable!() };
    for (k, v) in extra {
        m[&k] = v;
    }
    m
}

/// Both agents' apps get the event, as Slack sends one per app.
fn both(db: &FleetDb, id: &str, e: &Value) -> (Received, Received) {
    let now = db.clock().now();
    (
        receive(db.db(), "a", "UA", id, e, now).unwrap(),
        receive(db.db(), "b", "UB", id, e, now).unwrap(),
    )
}

#[test]
fn the_schema_only_adds() {
    assert_eq!(SCHEMA.non_additive(), None);
}

#[test]
fn a_retry_is_queued_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = db(dir.path(), &Arc::default());
    let e = msg("<@UA> hi", json!({}));
    let now = db.clock().now();
    let first = receive(db.db(), "a", "UA", "Ev1", &e, now).unwrap();
    assert!(matches!(first, Received::Queued { addressed: Addressed::Mention, .. }));
    assert_eq!(receive(db.db(), "a", "UA", "Ev1", &e, now).unwrap(), Received::Duplicate);
    assert_eq!(inbound::depth(db.db(), "a").unwrap(), 1);
}

#[test]
fn a_mention_reaches_only_its_agent_and_here_reaches_both() {
    let dir = tempfile::tempdir().unwrap();
    let db = db(dir.path(), &Arc::default());
    let (a, b) = both(&db, "Ev1", &msg("<@UA> can you", json!({})));
    assert!(matches!(a, Received::Queued { addressed: Addressed::Mention, .. }));
    assert!(matches!(b, Received::Queued { addressed: Addressed::Ambient, .. }));
    let (a, b) = both(&db, "Ev2", &msg("<!here> standup", json!({})));
    assert!(matches!(a, Received::Queued { addressed: Addressed::Broadcast, .. }));
    assert!(matches!(b, Received::Queued { addressed: Addressed::Broadcast, .. }));
    let items = inbound::pending(db.db(), "a", 100).unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].family, "slack");
    assert_eq!(items[0].event["addressed"], "mention");
    assert_eq!(items[0].event["text"], "<@UA> can you");
    assert_eq!(inbound::pending(db.db(), "b", 100).unwrap().len(), 2);
}

#[test]
fn a_reply_in_a_thread_the_agent_started_reaches_only_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = db(dir.path(), &Arc::default());
    let own = msg("I'll look", json!({"user": "UA", "ts": "1700.1"}));
    // Top level: b reads it as ambient.
    let (a, b) = both(&db, "Ev1", &own);
    assert_eq!(a, Received::Own);
    assert!(matches!(b, Received::Queued { addressed: Addressed::Ambient, .. }));
    let reply = msg("thanks", json!({"thread_ts": "1700.1", "ts": "1700.2"}));
    let (a, b) = both(&db, "Ev2", &reply);
    assert!(matches!(a, Received::Queued { addressed: Addressed::Thread, .. }));
    assert_eq!(b, Received::Skipped);
    // The thread is the agent's: a reply in another conversation is not.
    let elsewhere = msg("x", json!({"channel": "C2", "thread_ts": "1700.1"}));
    assert_eq!(both(&db, "Ev3", &elsewhere), (Received::Skipped, Received::Skipped));
}

#[test]
fn seen_rows_older_than_two_days_go() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let db = db(dir.path(), &clock);
    let e = msg("<@UA>", json!({}));
    receive(db.db(), "a", "UA", "Ev1", &e, clock.now()).unwrap();
    clock.advance(SEEN_KEEP + Duration::from_secs(1));
    let again = receive(db.db(), "a", "UA", "Ev1", &e, clock.now()).unwrap();
    assert!(matches!(again, Received::Queued { .. }));
    let n: i64 = db.db().query_row("SELECT COUNT(*) FROM slack_seen", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
}

#[test]
fn an_ack_deletes_only_the_callers_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = db(dir.path(), &Arc::default());
    both(&db, "Ev1", &msg("<!here>", json!({})));
    let a = inbound::pending(db.db(), "a", 100).unwrap();
    let b = inbound::pending(db.db(), "b", 100).unwrap();
    assert_eq!(inbound::ack(db.db(), "a", &[b[0].id]).unwrap(), 0);
    assert_eq!(inbound::ack(db.db(), "a", &[a[0].id, a[0].id]).unwrap(), 1);
    assert_eq!(inbound::depth(db.db(), "a").unwrap(), 0);
    assert_eq!(inbound::depth(db.db(), "b").unwrap(), 1);
    assert_eq!(inbound::pending(db.db(), "b", 0).unwrap(), []);
}

#[test]
fn apps_move_through_their_states_and_registered_bots_are_listed() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::default());
    let db = db(dir.path(), &clock);
    insert_app(db.db(), &new_app("a")).unwrap();
    insert_app(db.db(), &new_app("b")).unwrap();
    assert!(insert_app(db.db(), &new_app("a")).is_err());
    assert_eq!(app(db.db(), "a").unwrap().unwrap().state, AppState::Created);
    assert_eq!(app(db.db(), "zz").unwrap(), None);
    set_installed(db.db(), "a", "UA", "UOP").unwrap();
    set_installed(db.db(), "b", "UB", "UOP").unwrap();
    let a = app(db.db(), "a").unwrap().unwrap();
    assert_eq!((a.state, a.bot_user_id.as_deref()), (AppState::Installed, Some("UA")));
    assert_eq!(a.installed_by.as_deref(), Some("UOP"));
    assert!(bots(db.db()).unwrap().is_empty());
    set_registered(db.db(), "a").unwrap();
    assert_eq!(bots(db.db()).unwrap(), BTreeMap::from([("UA".into(), "a".into())]));
    receive(db.db(), "a", "UA", "Ev1", &msg("<@UA>", json!({})), clock.now()).unwrap();
    let rows = status(db.db()).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].state, rows[0].queue), (AppState::Registered, 1));
    assert_eq!(rows[0].last_event, Some(clock.now()));
    assert_eq!((rows[1].state, rows[1].last_event), (AppState::Installed, None));
    assert_eq!(AppState::Created.as_str(), "created");
    assert_eq!(serde_json::to_value(AppState::Registered).unwrap(), "registered");
}

#[test]
fn the_refresh_token_is_replaced_and_the_team_set_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = db(dir.path(), &Arc::default());
    assert_eq!(refresh_token(db.db()).unwrap(), None);
    set_refresh_token(db.db(), "r1").unwrap();
    set_team(db.db(), "T1").unwrap();
    set_refresh_token(db.db(), "r2").unwrap();
    set_team(db.db(), "T2").unwrap();
    assert_eq!(refresh_token(db.db()).unwrap().as_deref(), Some("r2"));
    let (n, team): (i64, String) = db
        .db()
        .query_row("SELECT COUNT(*), MAX(team_id) FROM slack_config", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((n, team.as_str()), (1, "T1"));
}

fn link(state: &str, agent: &str, expires: Timestamp) -> Link {
    Link { state: state.into(), agent: agent.into(), name: format!("{agent} bot"), expires }
}

#[test]
fn a_link_is_taken_once_and_not_after_it_expires() {
    let (dir, clock) = (tempfile::tempdir().unwrap(), Arc::new(FakeClock::default()));
    let db = db(dir.path(), &clock);
    let now = clock.now();
    let later = now.saturating_add(std::time::Duration::from_mins(30));
    add_link(db.db(), &link("s1", "a", later), now).unwrap();
    add_link(db.db(), &link("s2", "a", later), now).unwrap();
    assert_eq!(take_link(db.db(), "s1", now).unwrap(), Some(link("s1", "a", later)));
    assert_eq!(take_link(db.db(), "s1", now).unwrap(), None, "single use");
    assert_eq!(take_link(db.db(), "s2", later).unwrap(), None, "expired");
    assert_eq!(take_link(db.db(), "nope", now).unwrap(), None);
    // An expired link is dropped at the next add.
    add_link(db.db(), &link("s3", "b", now), now).unwrap();
    add_link(db.db(), &link("s4", "b", later), later).unwrap();
    let n: i64 = db.db().query_row("SELECT COUNT(*) FROM slack_links", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
}

#[test]
fn an_outcome_is_stored_until_the_next_link() {
    let (dir, clock) = (tempfile::tempdir().unwrap(), Arc::new(FakeClock::default()));
    let db = db(dir.path(), &clock);
    let now = clock.now();
    assert_eq!(outcome(db.db(), "a").unwrap(), None);
    set_outcome(db.db(), "a", &Ok("registered".into())).unwrap();
    assert_eq!(outcome(db.db(), "a").unwrap(), Some(Ok("registered".into())));
    let e = ErrorBody::new("unavailable", "no", Some("retry".into()));
    set_outcome(db.db(), "a", &Err(e.clone())).unwrap();
    assert_eq!(outcome(db.db(), "a").unwrap(), Some(Err(e)));
    add_link(db.db(), &link("s1", "a", now), now).unwrap();
    assert_eq!(outcome(db.db(), "a").unwrap(), None, "a new link clears it");
}
