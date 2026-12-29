//! The limits, the names and the refusals of chat.

use super::{agent, idem, operator, reader};
use crate::fleet::AgentName;
use crate::fleet::chat::{
    AttachRefused, BlobDisplay, BlobHash, ChatCaller, Conversation, IdemKey, MAX_ATTACHMENTS,
    MAX_BLOB_BYTES, MAX_KEY_BYTES, MAX_ROOM_SLUG, MAX_TEXT_BYTES, MessageBody, RoomId, RoomRefused,
    SendRefused, Sender, blob_display, check_attachments, may_post,
};

fn pm() -> AgentName {
    agent("pm")
}

fn hash() -> BlobHash {
    BlobHash::of(b"hi")
}

#[test]
fn a_room_slug_is_lowercase_letters_digits_and_dashes() {
    for ok in ["daffy", "ops-2", "-", "a"] {
        assert!(RoomId::is_valid(ok), "{ok}");
    }
    for bad in ["", "Daffy", "a_b", "dm", "a b", "é", "a/b"] {
        assert!(!RoomId::is_valid(bad), "{bad}");
    }
    let long = "a".repeat(MAX_ROOM_SLUG + 1);
    assert!(!RoomId::is_valid(&long));
    assert_eq!(RoomId::parse("dm"), Err(RoomRefused::InvalidSlug));
    assert_eq!(RoomId::parse("ops").unwrap().as_str(), "ops");
}

#[test]
fn attachments_are_capped_by_count_and_size() {
    assert_eq!(check_attachments(&[]), Ok(()));
    assert_eq!(check_attachments(&[MAX_BLOB_BYTES; MAX_ATTACHMENTS]), Ok(()));
    assert_eq!(check_attachments(&[1; MAX_ATTACHMENTS + 1]), Err(AttachRefused::TooManyFiles));
    assert_eq!(check_attachments(&[MAX_BLOB_BYTES + 1]), Err(AttachRefused::TooLarge));
}

#[test]
fn only_images_render_inline() {
    for mime in ["image/png", "image/jpeg", "image/gif", "image/webp"] {
        assert_eq!(blob_display(mime), BlobDisplay::InlineImage, "{mime}");
    }
    for mime in ["image/svg+xml", "text/plain", "application/pdf", ""] {
        assert_eq!(blob_display(mime), BlobDisplay::Download, "{mime}");
    }
    assert_eq!(BlobDisplay::InlineImage.as_str(), "inline");
    assert_eq!(BlobDisplay::Download.as_str(), "download");
}

#[test]
fn a_read_only_caller_cannot_post() {
    assert_eq!(may_post(&reader()), Err(SendRefused::ReadOnlyOperator));
    let app = ChatCaller::ExternalApp { id: "bot".to_owned(), can_write: false };
    assert_eq!(may_post(&app), Err(SendRefused::ReadOnlyOperator));
    assert_eq!(may_post(&operator()), Ok(Sender::Operator("op".to_owned())));
    assert_eq!(may_post(&ChatCaller::ControlSocket), Ok(Sender::Operator("operator".to_owned())));
    assert_eq!(may_post(&ChatCaller::Agent(pm())), Ok(Sender::Agent(pm())));
    let app = ChatCaller::ExternalApp { id: "bot".to_owned(), can_write: true };
    assert_eq!(may_post(&app), Ok(Sender::External("bot".to_owned())));
}

#[test]
fn a_message_needs_text_or_an_attachment() {
    assert!(MessageBody::default().is_empty());
    assert!(MessageBody::text("  \n ").is_empty());
    assert!(!MessageBody::text("hi").is_empty());
    let with_blob = MessageBody { text: String::new(), blobs: vec![hash()] };
    assert!(!with_blob.is_empty());
}

#[test]
fn a_message_text_has_a_cap() {
    assert!(!MessageBody::text("x".repeat(MAX_TEXT_BYTES)).is_too_long());
    assert!(MessageBody::text("x".repeat(MAX_TEXT_BYTES + 1)).is_too_long());
}

#[test]
fn an_idempotency_key_is_not_blank_and_not_long() {
    assert_eq!(IdemKey::parse("  "), Err(SendRefused::Empty));
    assert_eq!(idem(" pm/1/2 ").as_str(), "pm/1/2");
    let long = "k".repeat(MAX_KEY_BYTES + 1);
    assert_eq!(IdemKey::parse(&long), Err(SendRefused::TooLong));
}

#[test]
fn a_blob_hash_is_64_lowercase_hex() {
    let hash = hash();
    assert_eq!(hash.as_str().len(), 64);
    assert_eq!(BlobHash::parse(hash.as_str()), Some(hash.clone()));
    assert_eq!(BlobHash::parse(&hash.as_str().to_uppercase()), None);
    assert_eq!(BlobHash::parse(&hash.as_str()[1..]), None);
}

#[test]
fn a_conversation_key_round_trips() {
    let dm = Conversation::dm(pm());
    assert_eq!(dm.key(), "dm/pm");
    assert_eq!(Conversation::parse("dm/pm"), Some(dm));
    let room = Conversation::room(super::room("ops"));
    assert_eq!(room.key(), "room/ops");
    assert_eq!(Conversation::parse("room/ops"), Some(room));
    assert_eq!(Conversation::parse("room/dm"), None);
    assert_eq!(Conversation::parse("dm/"), None);
    assert_eq!(Conversation::parse("ops"), None);
}

#[test]
fn a_refusal_says_what_happened() {
    assert_eq!(SendRefused::Empty.to_string(), "a message needs text or an attachment");
    assert_eq!(AttachRefused::TooLarge.to_string(), "an attachment is too large");
    assert_eq!(RoomRefused::AlreadyExists.to_string(), "that room exists");
    let unknown = RoomRefused::UnknownAgent { name: "PM".to_owned() };
    assert_eq!(unknown.to_string(), "\"PM\" is not an agent's name");
}
