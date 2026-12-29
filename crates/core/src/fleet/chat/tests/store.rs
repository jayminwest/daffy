//! The store: rooms, one atomic post, its idempotency, and the reads.

use serde_json::json;

use super::{agent, body, db, idem, names, now, operator, queued, reader, room, text, with_room};
use crate::fleet::chat::{
    ChatCaller, Conversation, MAX_TEXT_BYTES, MessageBody, MessageId, Place, RoomError,
    RoomRefused, SendError, SendRefused, Sender, StoredBody,
};
use crate::fleet::chat::{
    create_room, get_message, list_messages, list_rooms, post, room_members, set_room_members,
    verify,
};

fn ops() -> Conversation {
    Conversation::room(room("ops"))
}

#[test]
fn a_room_is_created_with_its_members() {
    let (_dir, mut db) = db();
    create_room(&mut db, &room("ops"), &names(&["pm", "ops"]), &operator(), now()).unwrap();
    assert_eq!(list_rooms(&db).unwrap(), vec![room("ops")]);
    assert_eq!(room_members(&db, &room("ops")).unwrap(), vec![agent("ops"), agent("pm")]);
}

#[test]
fn a_second_room_with_the_same_slug_is_refused() {
    let (_dir, mut db) = db();
    with_room(&mut db, "ops", &["pm"]);
    let err = create_room(&mut db, &room("ops"), &names(&["pm"]), &operator(), now()).unwrap_err();
    assert!(matches!(err, RoomError::Refused(RoomRefused::AlreadyExists)));
}

#[test]
fn a_read_only_operator_cannot_change_a_room() {
    let (_dir, mut db) = db();
    let err = create_room(&mut db, &room("ops"), &names(&["pm"]), &reader(), now()).unwrap_err();
    assert!(matches!(err, RoomError::Refused(RoomRefused::ReadOnlyOperator)));
    let err = set_room_members(&mut db, &room("ops"), &names(&["pm"]), &reader()).unwrap_err();
    assert!(matches!(err, RoomError::Refused(RoomRefused::ReadOnlyOperator)));
}

#[test]
fn a_member_name_must_be_an_agents() {
    let (_dir, mut db) = db();
    let err = create_room(&mut db, &room("ops"), &names(&["PM"]), &operator(), now()).unwrap_err();
    assert!(matches!(err, RoomError::Refused(RoomRefused::UnknownAgent { .. })));
}

#[test]
fn setting_the_members_replaces_them() {
    let (_dir, mut db) = db();
    with_room(&mut db, "ops", &["pm", "ops"]);
    set_room_members(&mut db, &room("ops"), &names(&["pm"]), &operator()).unwrap();
    assert_eq!(room_members(&db, &room("ops")).unwrap(), vec![agent("pm")]);
    let err = set_room_members(&mut db, &room("gone"), &names(&["pm"]), &operator()).unwrap_err();
    assert!(matches!(err, RoomError::Refused(RoomRefused::UnknownRoom)));
}

#[test]
fn a_post_stores_the_message_and_queues_one_item_per_member() {
    let (_dir, mut db) = db();
    with_room(&mut db, "ops", &["pm", "ops"]);
    let place = Place::top(ops());
    let id = post(&mut db, &place, &operator(), &body("hello"), &idem("op/1"), now()).unwrap();
    let message = get_message(&db, id).unwrap().unwrap();
    assert_eq!(
        (message.id, message.conversation, message.thread, message.created_at),
        (id, ops(), None, now())
    );
    assert_eq!(
        (message.sender, message.body),
        (Sender::Operator("op".to_owned()), StoredBody::Live(body("hello")))
    );
    let queued = queued(&db);
    assert_eq!((queued.len(), queued[0].0.as_str(), queued[1].0.as_str()), (2, "ops", "pm"));
    let item = &queued[0].1;
    assert_eq!(
        (&item["kind"], &item["message_id"], &item["conversation"], &item["sender"]),
        (&json!("chat"), &json!(id.0), &json!("room/ops"), &json!("operator:op"))
    );
    assert_eq!(
        (&item["text"], &item["addressed"], &item["wake"]),
        (&json!("hello"), &json!("ambient"), &json!("defer"))
    );
}

#[test]
fn a_second_post_with_the_same_key_queues_nothing() {
    let (_dir, mut db) = db();
    let place = Place::top(Conversation::dm(agent("pm")));
    let first = post(&mut db, &place, &operator(), &body("hello"), &idem("op/1"), now()).unwrap();
    assert!(verify(&db, &idem("op/1")).unwrap());
    assert!(!verify(&db, &idem("op/2")).unwrap());
    let again = post(&mut db, &place, &operator(), &body("other"), &idem("op/1"), now()).unwrap();
    assert_eq!(again, first);
    assert_eq!(queued(&db).len(), 1);
    let stored = get_message(&db, first).unwrap().unwrap();
    assert_eq!(stored.body, StoredBody::Live(body("hello")));
}

#[test]
fn a_blank_or_oversized_message_is_refused() {
    let (_dir, mut db) = db();
    let place = Place::top(Conversation::dm(agent("pm")));
    let err = post(&mut db, &place, &operator(), &body("  "), &idem("k1"), now()).unwrap_err();
    assert!(matches!(err, SendError::Refused(SendRefused::Empty)));
    let long = MessageBody::text("x".repeat(MAX_TEXT_BYTES + 1));
    let err = post(&mut db, &place, &operator(), &long, &idem("k2"), now()).unwrap_err();
    assert!(matches!(err, SendError::Refused(SendRefused::TooLong)));
    assert_eq!(queued(&db).len(), 0);
}

#[test]
fn a_read_only_operator_cannot_post() {
    let (_dir, mut db) = db();
    let place = Place::top(Conversation::dm(agent("pm")));
    let err = post(&mut db, &place, &reader(), &body("hi"), &idem("k1"), now()).unwrap_err();
    assert!(matches!(err, SendError::Refused(SendRefused::ReadOnlyOperator)));
}

#[test]
fn an_unknown_room_is_refused() {
    let (_dir, mut db) = db();
    let place = Place::top(Conversation::room(room("gone")));
    let err = post(&mut db, &place, &operator(), &body("hi"), &idem("k1"), now()).unwrap_err();
    assert!(matches!(err, SendError::Refused(SendRefused::UnknownTarget)));
}

#[test]
fn a_thread_root_must_be_a_top_level_message_of_the_same_conversation() {
    let (_dir, mut db) = db();
    with_room(&mut db, "ops", &["pm"]);
    let elsewhere = Place::top(Conversation::dm(agent("pm")));
    let other = post(&mut db, &elsewhere, &operator(), &body("hi"), &idem("k1"), now()).unwrap();
    let wrong = Place::in_thread(ops(), other);
    let err = post(&mut db, &wrong, &operator(), &body("hi"), &idem("k2"), now()).unwrap_err();
    assert!(matches!(err, SendError::Refused(SendRefused::UnknownTarget)));
    let root = post(&mut db, &Place::top(ops()), &operator(), &body("root"), &idem("k3"), now());
    let thread = Place::in_thread(ops(), root.unwrap());
    let reply = post(&mut db, &thread, &operator(), &body("reply"), &idem("k4"), now()).unwrap();
    let nested = Place::in_thread(ops(), reply);
    let err = post(&mut db, &nested, &operator(), &body("hi"), &idem("k5"), now()).unwrap_err();
    assert!(matches!(err, SendError::Refused(SendRefused::UnknownTarget)));
}

#[test]
fn a_thread_reply_wakes_only_the_members_who_wrote_in_it() {
    let (_dir, mut db) = db();
    with_room(&mut db, "ops", &["ops", "pm"]);
    let root = post(&mut db, &Place::top(ops()), &operator(), &body("root"), &idem("k1"), now());
    let root = root.unwrap();
    let thread = Place::in_thread(ops(), root);
    let pm = ChatCaller::Agent(agent("pm"));
    post(&mut db, &thread, &pm, &body("mine"), &idem("pm/1/1"), now()).unwrap();
    post(&mut db, &thread, &operator(), &body("more"), &idem("k2"), now()).unwrap();
    let queued = queued(&db);
    // The root reaches both members, pm's own reply reaches nobody, and the
    // operator's reply reaches pm, who wrote in the thread.
    assert_eq!(queued.len(), 3);
    assert_eq!(queued[2].0, "pm");
    assert_eq!(queued[2].1["addressed"], "thread");
    assert_eq!(queued[2].1["wake"], "now");
    assert_eq!(queued[2].1["thread_id"], root.0);
}

#[test]
fn a_mention_wakes_the_member_it_names() {
    let (_dir, mut db) = db();
    with_room(&mut db, "ops", &["ops", "pm"]);
    post(&mut db, &Place::top(ops()), &operator(), &body("@pm hello"), &idem("k1"), now()).unwrap();
    let queued = queued(&db);
    assert_eq!(queued.len(), 2);
    assert_eq!(queued[0].0, "ops");
    assert_eq!(queued[0].1["addressed"], "ambient");
    assert_eq!(queued[1].0, "pm");
    assert_eq!(queued[1].1["addressed"], "mention");
    assert_eq!(queued[1].1["wake"], "now");
}

#[test]
fn messages_list_newest_first_and_page_back() {
    let (_dir, mut db) = db();
    let place = Place::top(Conversation::dm(agent("pm")));
    let lines = ["one", "two", "three"];
    for (i, line) in lines.iter().copied().enumerate() {
        let key = format!("k{i}");
        post(&mut db, &place, &operator(), &body(line), &idem(&key), now()).unwrap();
    }
    let all = list_messages(&db, &place.conversation, None, None, 10).unwrap();
    let texts: Vec<String> = all.iter().map(text).collect();
    assert_eq!(texts, vec!["three", "two", "one"]);
    let page = list_messages(&db, &place.conversation, None, Some(all[1].id), 10).unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id, all[2].id);
    assert_eq!(list_messages(&db, &place.conversation, None, None, 2).unwrap().len(), 2);
    assert_eq!(list_messages(&db, &ops(), None, None, 10).unwrap(), vec![]);
    assert_eq!(get_message(&db, MessageId(99)).unwrap(), None);
}
