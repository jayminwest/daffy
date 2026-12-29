//! The chat module's tests: its pure policy ([`policy`] and [`routing`]) and
//! its store ([`store`] and [`attachments`]).

use std::sync::Arc;

use serde_json::Value;

use super::*;
use crate::fleet::{AgentName, BASE, DB, FleetDb};
use crate::{Clock, FakeClock, Timestamp};

mod attachments;
mod policy;
mod routing;
mod store;

/// The `inbound` queue, which another feature's schema owns: a test that
/// reads what a send queued makes the table itself, so this module does not
/// care which feature owns it.
const INBOUND: &str = "CREATE TABLE IF NOT EXISTS inbound (
   id       INTEGER PRIMARY KEY,
   agent    TEXT    NOT NULL,
   family   TEXT    NOT NULL,
   item     TEXT    NOT NULL,
   received INTEGER NOT NULL
 );";

/// A migrated `fleet.db` in a temporary directory, and the directory that
/// holds it.
fn db() -> (tempfile::TempDir, FleetDb) {
    let dir = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let mut db = FleetDb::open(&dir.path().join(DB), clock).unwrap();
    db.migrate(&[BASE, SCHEMA]).unwrap();
    db.db().execute_batch(INBOUND).unwrap();
    (dir, db)
}

/// The time every test writes at.
fn now() -> Timestamp {
    FakeClock::START
}

/// `name` as an agent's name.
fn agent(name: &str) -> AgentName {
    AgentName::parse(name).unwrap()
}

/// `names` as the member list of a room.
fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| String::from(*name)).collect()
}

/// `slug` as a room's id.
fn room(slug: &str) -> RoomId {
    RoomId::parse(slug).unwrap()
}

/// The operator, who may write.
fn operator() -> ChatCaller {
    ChatCaller::Operator { id: "op".to_owned(), read_only: false }
}

/// The operator, read-only.
fn reader() -> ChatCaller {
    ChatCaller::Operator { id: "op".to_owned(), read_only: true }
}

/// A body of `text` and no attachment.
fn body(text: &str) -> MessageBody {
    MessageBody::text(text)
}

/// `key` as a send's idempotency key.
fn idem(key: &str) -> IdemKey {
    IdemKey::parse(key).unwrap()
}

/// Room `slug` with `members`, created by the operator.
fn with_room(db: &mut FleetDb, slug: &str, members: &[&str]) {
    create_room(db, &room(slug), &names(members), &operator(), now()).unwrap();
}

/// What is queued: `(agent, event)` per `inbound` row, oldest first.
fn queued(db: &FleetDb) -> Vec<(String, Value)> {
    let sql = "SELECT agent, item FROM inbound ORDER BY id";
    let mut stmt = db.db().prepare(sql).unwrap();
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)));
    let mut out = Vec::new();
    for row in rows.unwrap() {
        let (agent, item) = row.unwrap();
        out.push((agent, serde_json::from_str(&item).unwrap()));
    }
    out
}

/// The text of `message`, a redacted one as `""`.
fn text(message: &Message) -> String {
    match &message.body {
        StoredBody::Live(body) => body.text.clone(),
        StoredBody::Redacted { .. } => String::new(),
    }
}

#[test]
fn the_schema_only_adds() {
    assert_eq!(SCHEMA.non_additive(), None);
}

#[test]
fn a_chat_item_is_queued_in_the_web_family() {
    let (_dir, mut db) = db();
    let place = Place::top(Conversation::dm(agent("pm")));
    post(&mut db, &place, &operator(), &body("hi"), &idem("k1"), now()).unwrap();
    let family = db.db().query_row("SELECT family FROM inbound", [], |r| r.get::<_, String>(0));
    assert_eq!(family.unwrap(), FAMILY);
}
