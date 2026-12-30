//! Chat in the stress fixture (`dash_stress`, `fleetd/dashboard-design.md`,
//! "Stress fixture"; `fleetd/chat.md`): a DM with `pm` carrying safe Markdown,
//! a long report, an inline image, a downloadable file and a redacted
//! message; a room `stress-ops` with two agents, top-level reports and a
//! thread of replies. `audit-pages.txt` names the pages.

use daffy_core::fleet::chat::{
    self, BlobHash, ChatCaller, Conversation, IdemKey, MessageBody, MessageId, Place, RoomId,
};
use daffy_core::fleet::{AgentName, FleetDb};
use daffy_core::{Clock, Timestamp};

use super::OPERATOR;
use super::dash_stress;
use super::dashboard_reads::World;

/// The room of the stress fixture: ten characters.
const ROOM: &str = "stress-ops";
/// The room's thread root: message 6 of a fresh `fleet.db`.
const THREAD: i64 = 6;
/// A PNG's first bytes: enough for an image's type and hash.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nstress";
/// A log's bytes: a downloadable attachment.
const LOG: &[u8] = b"line one\nline two\n";

/// Safe Markdown of every block and inline form the chat pages draw:
/// headings `h1` to `h6`, lists, code, emphasis, a link and a line break.
const MARKDOWN: &str = r"# Status report

## Summary

### Notes

#### Detail

##### Fine print

###### Footnote

One *italic* word and one **bold** word with `inline code` and a [link](https://example.com/status).
A second line of the same paragraph.

1. First step
2. Second step
3. Third step

- bullet one
- bullet two

```text
cargo xtask check-all --bail
```
";

/// Posts `text` to `place` as `caller`, with the idempotency key `key`.
fn post_text(
    db: &mut FleetDb,
    place: &Place,
    caller: &ChatCaller,
    text: impl Into<String>,
    key: &str,
    now: Timestamp,
) -> MessageId {
    let key = IdemKey::parse(key).unwrap();
    chat::post(db, place, caller, &MessageBody::text(text), &key, now).unwrap()
}

/// Stores `data` as a blob of `mime` called `name`, and gives its hash.
fn attach(
    db: &mut FleetDb,
    caller: &ChatCaller,
    name: &str,
    mime: &str,
    data: &[u8],
    now: Timestamp,
) -> BlobHash {
    chat::store_blob(db, caller, name, mime, data, now).unwrap().hash
}

/// The DM with `pm`: messages 1 to 5.
fn dm(db: &mut FleetDb, who: &ChatCaller, manager: &AgentName, now: Timestamp) {
    let place = Place::top(Conversation::dm(manager.clone()));
    let agent = ChatCaller::Agent(manager.clone());
    post_text(db, &place, who, MARKDOWN, "stress/1", now);
    post_text(db, &place, &agent, dash_stress::markdown(1, 4000), "stress/2", now);
    let image = attach(db, who, "screen.png", "image/png", PNG, now);
    let log = attach(db, who, "build.log", "text/plain", LOG, now);
    let body = MessageBody { text: "Screenshot and log.".into(), blobs: vec![image, log] };
    let key = IdemKey::parse("stress/3").unwrap();
    chat::post(db, &place, who, &body, &key, now).unwrap();
    let secret = post_text(db, &place, who, "a secret to redact", "stress/4", now);
    chat::redact(db, secret, who, now).unwrap();
    let tail = format!(
        "Merged. {} The change is in `crates/fleetd/src/features/dashboard/chat`.",
        dash_stress::prose("Done:", 600),
    );
    post_text(db, &place, &agent, tail, "stress/5", now);
}

/// The room `stress-ops` and its thread: messages 6 to 10.
fn room(
    db: &mut FleetDb,
    who: &ChatCaller,
    manager: &AgentName,
    coder: &AgentName,
    now: Timestamp,
) {
    let slug = RoomId::parse(ROOM).unwrap();
    let members = [manager.as_str().to_owned(), coder.as_str().to_owned()];
    chat::create_room(db, &slug, &members, who, now).unwrap();
    let conv = Conversation::Room(slug);
    let top = Place::top(conv.clone());
    let root = post_text(db, &top, who, dash_stress::markdown(2, 3000), "stress/6", now);
    assert_eq!(root, MessageId(THREAD), "the audit list names thread {THREAD}");
    let agent = ChatCaller::Agent(manager.clone());
    post_text(db, &top, &agent, dash_stress::markdown(3, 2500), "stress/7", now);
    let other = ChatCaller::Agent(coder.clone());
    let build = "Build finished.\n\n```\nok 412 passed; 0 failed\n```";
    post_text(db, &top, &other, build, "stress/8", now);
    let thread = Place::in_thread(conv, root);
    post_text(db, &thread, who, "Thanks; the **summary** looks right.", "stress/9", now);
    let reply = "Noted. I will file a seed for the [slow lane](https://example.com/lanes).";
    post_text(db, &thread, &agent, reply, "stress/10", now);
}

/// Seeds the chat of the stress fixture: the DM with `pm` and the room
/// `stress-ops` with its thread.
pub(super) fn seed(w: &World) {
    let now = w.clock.now();
    let who = ChatCaller::Operator { id: OPERATOR.to_owned(), read_only: false };
    let manager = AgentName::parse("pm").unwrap();
    let coder = AgentName::parse("code-1").unwrap();
    w.fleetd
        .fleet()
        .write(|db| {
            dm(db, &who, &manager, now);
            room(db, &who, &manager, &coder, now);
            Ok(())
        })
        .unwrap();
}
