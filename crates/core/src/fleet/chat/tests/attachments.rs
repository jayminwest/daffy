//! Attachments, redaction and the read cursor: the blobs of a message, what
//! a redaction clears, and what an operator has seen.

use super::{agent, body, db, idem, now, operator, queued, reader};
use crate::fleet::FleetDb;
use crate::fleet::chat::{
    AttachError, AttachRefused, BlobDisplay, BlobHash, ChatCaller, Conversation, MAX_BLOB_BYTES,
    MessageBody, MessageId, Place, RedactError, RedactRefused, SendError, SendRefused, StoredBody,
    fetch_blob, get_message, list_messages, mark_read, post, redact, store_blob, unread_count,
};

fn dm() -> Place {
    Place::top(Conversation::dm(agent("pm")))
}

fn attached(text: &str, hash: &BlobHash) -> MessageBody {
    MessageBody { text: text.to_owned(), blobs: vec![hash.clone()] }
}

fn blobs(db: &FleetDb) -> i64 {
    db.db().query_row("SELECT COUNT(*) FROM chat_blobs", [], |r| r.get(0)).unwrap()
}

#[test]
fn a_blob_round_trips() {
    let (_dir, mut db) = db();
    let meta = store_blob(&mut db, &operator(), "shot.png", "image/png", b"png", now()).unwrap();
    assert_eq!(meta.bytes, 3);
    assert_eq!(meta.hash, BlobHash::of(b"png"));
    assert_eq!(meta.display(), BlobDisplay::InlineImage);
    let (stored, data) = fetch_blob(&db, &meta.hash).unwrap().unwrap();
    assert_eq!(stored, meta);
    assert_eq!(data, b"png".to_vec());
    assert_eq!(fetch_blob(&db, &BlobHash::of(b"other")).unwrap(), None);
}

#[test]
fn the_same_bytes_are_one_blob() {
    let (_dir, mut db) = db();
    let first = store_blob(&mut db, &operator(), "a.txt", "text/plain", b"same", now()).unwrap();
    let second = store_blob(&mut db, &operator(), "b.txt", "text/plain", b"same", now()).unwrap();
    assert_eq!(first.hash, second.hash);
    assert_eq!(second.name, "b.txt");
    let (stored, _data) = fetch_blob(&db, &first.hash).unwrap().unwrap();
    assert_eq!(stored, second);
    assert_eq!(blobs(&db), 1);
}

#[test]
fn a_blob_is_refused_over_the_limit_or_for_a_read_only_caller() {
    let (_dir, mut db) = db();
    let big = vec![0_u8; usize::try_from(MAX_BLOB_BYTES).unwrap() + 1];
    let err = store_blob(&mut db, &operator(), "big", "application/octet-stream", &big, now());
    assert!(matches!(err.unwrap_err(), AttachError::Refused(AttachRefused::TooLarge)));
    let err = store_blob(&mut db, &reader(), "a.txt", "text/plain", b"x", now());
    assert!(matches!(err.unwrap_err(), AttachError::Send(SendRefused::ReadOnlyOperator)));
    assert_eq!(blobs(&db), 0);
}

#[test]
fn a_post_carries_its_attachments() {
    let (_dir, mut db) = db();
    let meta = store_blob(&mut db, &operator(), "shot.png", "image/png", b"png", now()).unwrap();
    let message = attached("look", &meta.hash);
    let id = post(&mut db, &dm(), &operator(), &message, &idem("k1"), now()).unwrap();
    let stored = get_message(&db, id).unwrap().unwrap();
    assert_eq!(stored.body, StoredBody::Live(message));
    let queued = queued(&db);
    assert_eq!(queued[0].1["attachments"][0]["name"], "shot.png");
    assert_eq!(queued[0].1["attachments"][0]["mime"], "image/png");
    assert_eq!(queued[0].1["attachments"][0]["bytes"], 3);
    assert_eq!(queued[0].1["attachments"][0]["hash"], meta.hash.as_str());
}

#[test]
fn a_post_with_an_unstored_blob_is_refused() {
    let (_dir, mut db) = db();
    let message = attached("look", &BlobHash::of(b"nope"));
    let err = post(&mut db, &dm(), &operator(), &message, &idem("k1"), now()).unwrap_err();
    assert!(matches!(
        err,
        SendError::Refused(SendRefused::AttachmentRefused(AttachRefused::MissingOrUnreadable))
    ));
    assert_eq!(queued(&db).len(), 0);
}

#[test]
fn a_redaction_clears_the_body_and_keeps_the_thread() {
    let (_dir, mut db) = db();
    let place = dm();
    let root = post(&mut db, &place, &operator(), &body("secret"), &idem("k1"), now()).unwrap();
    let thread = Place::in_thread(place.conversation.clone(), root);
    let pm = ChatCaller::Agent(agent("pm"));
    let reply = post(&mut db, &thread, &pm, &body("ack"), &idem("k2"), now());
    redact(&mut db, root, &operator(), now()).unwrap();
    let message = get_message(&db, root).unwrap().unwrap();
    assert_eq!(message.body, StoredBody::Redacted { by: "op".to_owned(), at: now() });
    let reply = get_message(&db, reply.unwrap()).unwrap().unwrap();
    assert_eq!(reply.thread, Some(root));
    assert_eq!(list_messages(&db, &place.conversation, Some(root), None, 10).unwrap().len(), 1);
}

#[test]
fn a_redaction_drops_only_the_unreferenced_blobs() {
    let (_dir, mut db) = db();
    let kept = store_blob(&mut db, &operator(), "kept.txt", "text/plain", b"kept", now()).unwrap();
    let gone = store_blob(&mut db, &operator(), "gone.txt", "text/plain", b"gone", now()).unwrap();
    let keep = attached("keep", &kept.hash);
    post(&mut db, &dm(), &operator(), &keep, &idem("k1"), now()).unwrap();
    let drop = attached("drop", &gone.hash);
    let id = post(&mut db, &dm(), &operator(), &drop, &idem("k2"), now()).unwrap();
    redact(&mut db, id, &operator(), now()).unwrap();
    assert!(fetch_blob(&db, &kept.hash).unwrap().is_some());
    assert_eq!(fetch_blob(&db, &gone.hash).unwrap(), None);
    assert_eq!(blobs(&db), 1);
}

#[test]
fn a_redaction_of_an_unknown_message_or_by_a_reader_is_refused() {
    let (_dir, mut db) = db();
    let err = redact(&mut db, MessageId(99), &operator(), now()).unwrap_err();
    assert!(matches!(err, RedactError::Refused(RedactRefused::UnknownMessage)));
    let id = post(&mut db, &dm(), &operator(), &body("hi"), &idem("k1"), now()).unwrap();
    let err = redact(&mut db, id, &reader(), now()).unwrap_err();
    assert!(matches!(err, RedactError::Refused(RedactRefused::ReadOnlyOperator)));
    let err = redact(&mut db, id, &ChatCaller::Agent(agent("pm")), now()).unwrap_err();
    assert!(matches!(err, RedactError::Refused(RedactRefused::ReadOnlyOperator)));
}

#[test]
fn unread_counts_follow_the_read_cursor() {
    let (_dir, mut db) = db();
    let place = dm();
    let conversation = place.conversation.clone();
    let first = post(&mut db, &place, &operator(), &body("one"), &idem("k1"), now()).unwrap();
    post(&mut db, &place, &operator(), &body("two"), &idem("k2"), now()).unwrap();
    assert_eq!(unread_count(&db, "op", &conversation).unwrap(), 0);
    let pm = ChatCaller::Agent(agent("pm"));
    let last = post(&mut db, &place, &pm, &body("hi"), &idem("pm/1/1"), now()).unwrap();
    assert_eq!(unread_count(&db, "op", &conversation).unwrap(), 1);
    mark_read(&mut db, "op", &conversation, last).unwrap();
    assert_eq!(unread_count(&db, "op", &conversation).unwrap(), 0);
    mark_read(&mut db, "op", &conversation, first).unwrap();
    assert_eq!(unread_count(&db, "op", &conversation).unwrap(), 0);
    assert_eq!(unread_count(&db, "other", &conversation).unwrap(), 3);
}
