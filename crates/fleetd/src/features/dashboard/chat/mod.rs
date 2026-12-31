//! The `/chat/*` pages (`fleetd/chat.md`, "`/chat/*` pages";
//! `fleetd/dashboard.md`, "Chat (`/chat/*`)"): the operator's web UI for
//! DMs with the fleet's agents, rooms and threads. The data and the rules
//! are `daffy_core::fleet::chat`'s; the JSON API and the blob routes are
//! `features::chat`'s, mounted beside these.
//!
//! - `pages`: `GET /chat`, `/chat/dm/<agent>`, `/chat/rooms/<room>` and
//!   `/chat/rooms/<room>/<thread>`, server-rendered from the `ui`
//!   components with no script.
//! - `post`: a `POST` of a message, a room and its members, a read cursor
//!   and a redaction: 303 on success, 409 with the page and the error box
//!   on a refusal (`fleetd/dashboard.md`, "Actions").
//! - `stream`: each conversation's `<path>/stream`, SSE `patch`es that
//!   append a new message and replace a redacted one, with
//!   `chat_messages.id` as the cursor.
//! - `render`: a `chat::Message` as the `ui::chat` components draw it;
//!   `store`: the reads and writes of `fleet.db`; `form`: a composer's
//!   URL-encoded or multipart body.
//!
//! A `GET` changes nothing (invariant 11): the read cursor advances from
//! the page's `dash.js` with `POST /chat/<conv>/read`, or from the page's
//! Mark read form with no script.

mod directory;
mod form;
mod pages;
mod post;
mod render;
mod sidebar;
mod store;
mod stream;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};

use super::Dash;

pub(super) use self::store::unread_total;

/// The most bytes of one composer's post: [`MAX_BLOB_BYTES`] and room for
/// a multipart form's headers and boundaries, as `features::chat`'s
/// upload routes take.
///
/// [`MAX_BLOB_BYTES`]: daffy_core::fleet::chat::MAX_BLOB_BYTES
const UPLOAD: usize = 24 * 1024 * 1024;

/// The routes of the `/chat/*` pages, for the dashboard's router.
pub(super) fn routes() -> Router<Dash> {
    Router::new()
        .route("/chat", get(pages::index))
        .route("/chat/stream", get(stream::index_stream))
        .route("/chat/rooms", post(post::create_room))
        .route("/chat/dm/{agent}", get(pages::dm).post(post::dm))
        .route("/chat/dm/{agent}/read", post(post::read_dm))
        .route("/chat/dm/{agent}/stream", get(stream::dm_stream))
        .route("/chat/rooms/{room}", get(pages::room).post(post::room))
        .route("/chat/rooms/{room}/read", post(post::read_room))
        .route("/chat/room/{room}/read", post(post::read_room))
        .route("/chat/rooms/{room}/stream", get(stream::room_stream))
        .route("/chat/rooms/{room}/members", post(post::members))
        .route("/chat/rooms/{room}/{thread}", get(pages::thread).post(post::reply))
        .route("/chat/rooms/{room}/{thread}/stream", get(stream::thread_stream))
        .route("/chat/messages/{id}/redact", post(post::redact))
        .layer(DefaultBodyLimit::max(UPLOAD))
}

/// A new `msg_id` for a composer: 16 random bytes in hex (O22).
pub(super) fn msg_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
