//! Each chat page's stream (`fleetd/chat.md`, "`/chat/*` pages";
//! `fleetd/dashboard.md`, "Live updates"): `<path>/stream`, SSE `patch`es
//! that append a new message and replace a redacted one, with the
//! `chat_messages.id` it sent as the cursor. A reconnect with
//! `Last-Event-ID` (or `after`) resumes after it.

use std::collections::HashMap;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Uri};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use daffy_core::fleet::chat::{self, AttachmentMeta, Conversation, Message, MessageId, RoomId};
use daffy_core::fleet::{AgentName, FleetDb, FleetError};
use serde_json::json;
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior};

use super::pages;
use super::render;
use super::store;
use crate::Fleet;
use crate::changes::Reads;
use crate::features::auth::Operator;
use crate::features::dashboard::ui::chat::{self as ui_chat, LinkView};
use crate::features::dashboard::ui::limits;
use crate::features::dashboard::{Dash, blocking};
use crate::fleet::error_body;

/// The least time between two renders of one stream: a burst of writes is
/// one batch, well within the second of invariant 3.
const GAP: Duration = Duration::from_millis(250);

/// One stream's state: its conversation, its thread root, the page path
/// its redaction forms return to, its cursor (the newest id it sent) and
/// the HTML of each message it last rendered.
struct Live {
    conv: Conversation,
    root: Option<MessageId>,
    back: String,
    cursor: Option<i64>,
    seen: HashMap<i64, String>,
}

/// `GET /chat/stream`: the `/chat` list's stream. The list has no feed to
/// patch, so it carries only pings, as every page's stream has one.
pub(super) async fn index_stream(State(d): State<Dash>, _: Operator) -> Response {
    let (tx, rx) = mpsc::channel(1);
    limits::spawn(ping_only(d.fleet.clone(), tx));
    Sse::new(Events(rx)).into_response()
}

/// Pings every `dashboard.ping` until the browser goes or a stop starts.
async fn ping_only(fleet: Fleet, tx: mpsc::Sender<Event>) {
    let every = fleet.settings().ping;
    let mut ping = tokio::time::interval_at(Instant::now() + every, every);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ping.tick() => {
                let e = Event::default().comment("ping").event("ping").data("ping");
                if tx.send(e).await.is_err() {
                    return;
                }
            }
            () = tx.closed() => return,
            () = fleet.stopping() => return,
        }
    }
}

/// `GET /chat/dm/<agent>/stream`: a DM's new and redacted messages.
pub(super) async fn dm_stream(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(agent): Path<String>,
    Query(q): Query<Vec<(String, String)>>,
) -> Response {
    let path = uri.path().to_owned();
    let Ok(name) = AgentName::parse(&agent) else {
        let what = format!("there is no agent {agent}.");
        return pages::missing(&d, &user, &headers, &path, &what).await;
    };
    let known = name.clone();
    let found = store::read(&d.fleet, move |db| store::known_agent(db, &known)).await;
    match found {
        Ok(true) => {}
        Ok(false) => {
            let what = format!("there is no agent {}.", name.as_str());
            return pages::missing(&d, &user, &headers, &path, &what).await;
        }
        Err(e) => return d.failed(&user, &headers, &path, &e).await,
    }
    let back = format!("/chat/dm/{}", name.as_str());
    let live = Live {
        conv: Conversation::Dm(name),
        root: None,
        back,
        cursor: cursor(&headers, &q),
        seen: HashMap::new(),
    };
    stream(&d, live)
}

/// `GET /chat/rooms/<room>/stream`: a room's new and redacted messages.
pub(super) async fn room_stream(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(room): Path<String>,
    Query(q): Query<Vec<(String, String)>>,
) -> Response {
    let path = uri.path().to_owned();
    let Ok(slug) = RoomId::parse(&room) else {
        let what = format!("there is no room {room}.");
        return pages::missing(&d, &user, &headers, &path, &what).await;
    };
    let here = slug.clone();
    let found = store::read(&d.fleet, move |db| store::room_exists(db, &here)).await;
    match found {
        Ok(true) => {}
        Ok(false) => {
            let what = format!("there is no room {}.", slug.as_str());
            return pages::missing(&d, &user, &headers, &path, &what).await;
        }
        Err(e) => return d.failed(&user, &headers, &path, &e).await,
    }
    let back = format!("/chat/rooms/{}", slug.as_str());
    let live = Live {
        conv: Conversation::Room(slug),
        root: None,
        back,
        cursor: cursor(&headers, &q),
        seen: HashMap::new(),
    };
    stream(&d, live)
}

/// `GET /chat/rooms/<room>/<thread>/stream`: a thread's new and redacted
/// messages.
pub(super) async fn thread_stream(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path((room, thread)): Path<(String, String)>,
    Query(q): Query<Vec<(String, String)>>,
) -> Response {
    let path = uri.path().to_owned();
    let (Ok(slug), Ok(top_id)) = (RoomId::parse(&room), thread.parse::<i64>()) else {
        let what = format!("there is no thread {thread} in #{room}.");
        return pages::missing(&d, &user, &headers, &path, &what).await;
    };
    let conv = Conversation::Room(slug.clone());
    let root_id = MessageId(top_id);
    let (here, check) = (slug.clone(), conv.clone());
    let found = store::read(&d.fleet, move |db| {
        if !store::room_exists(db, &here)? {
            return Ok(false);
        }
        let Some(top) = chat::get_message(db, root_id)? else { return Ok(false) };
        Ok(top.conversation == check && top.thread.is_none())
    })
    .await;
    match found {
        Ok(true) => {}
        Ok(false) => {
            let what = format!("there is no thread {top_id} in #{room}.");
            return pages::missing(&d, &user, &headers, &path, &what).await;
        }
        Err(e) => return d.failed(&user, &headers, &path, &e).await,
    }
    let back = format!("/chat/rooms/{}/{top_id}", slug.as_str());
    let live = Live {
        conv: Conversation::Room(slug),
        root: Some(root_id),
        back,
        cursor: cursor(&headers, &q),
        seen: HashMap::new(),
    };
    stream(&d, live)
}

/// The stream's start: `Last-Event-ID`, else `after` of the query.
fn cursor(headers: &HeaderMap, q: &[(String, String)]) -> Option<i64> {
    let header = headers.get("last-event-id").and_then(|v| v.to_str().ok());
    let after = q.iter().find(|(k, _)| k == "after").map(|(_, v)| v.as_str());
    header.or(after).and_then(|v| v.trim().parse().ok())
}

/// The SSE answer: `live`'s patches until the browser goes or a stop
/// starts.
fn stream(d: &Dash, live: Live) -> Response {
    let (tx, rx) = mpsc::channel(16);
    limits::spawn(run(d.fleet.clone(), live, tx));
    Sse::new(Events(rx)).into_response()
}

/// The body: the events [`run`] sends.
struct Events(mpsc::Receiver<Event>);

impl futures_core::Stream for Events {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx).map(|e| e.map(Ok))
    }
}

async fn run(fleet: Fleet, live: Live, tx: mpsc::Sender<Event>) {
    let state = Arc::new(Mutex::new(live));
    let mut wake = fleet.changes().wake(Reads::All);
    let every = fleet.settings().ping;
    let mut ping = tokio::time::interval_at(Instant::now() + every, every);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let at = Instant::now();
        let (f, s) = (fleet.clone(), state.clone());
        let out = blocking(move || {
            let db = f.reader().map_err(|e| error_body(&e))?;
            let mut live = s.lock().unwrap_or_else(PoisonError::into_inner);
            step(&db, &mut live).map_err(|e| error_body(&e))
        })
        .await;
        if let Ok(events) = out {
            for e in events {
                if tx.send(e).await.is_err() {
                    return;
                }
            }
        }
        loop {
            tokio::select! {
                () = wake.changed() => break,
                _ = ping.tick() => {
                    let e = Event::default().comment("ping").event("ping").data("ping");
                    if tx.send(e).await.is_err() {
                        return;
                    }
                }
                () = tx.closed() => return,
                // The stream ends, so a stop does not wait for it; the
                // browser's `EventSource` reconnects.
                () = fleet.stopping() => return,
            }
        }
        tokio::time::sleep_until(at + GAP).await;
    }
}

/// The patches from what `live` sent to `db`'s feed: a new message is
/// appended, a redacted one replaced in place. The first look only
/// records what the page has.
fn step(db: &FleetDb, live: &mut Live) -> Result<Vec<Event>, FleetError> {
    let messages = store::feed(db, &live.conv, live.root)?;
    let metas = store::metas_of(db, &messages)?;
    let agents = store::agents_of(db, &live.conv)?;
    let mut events = Vec::new();
    let Some(mut cursor) = live.cursor else {
        let mut newest = 0;
        for (m, meta) in messages.iter().zip(&metas) {
            let html = fragment(m, meta, &agents, live);
            live.seen.insert(m.id.0, html);
            newest = newest.max(m.id.0);
        }
        live.cursor = Some(newest);
        return Ok(events);
    };
    let mut appended = false;
    for (m, meta) in messages.iter().zip(&metas) {
        let id = m.id.0;
        let html = fragment(m, meta, &agents, live);
        let old = live.seen.get(&id).cloned();
        if old.as_deref() == Some(html.as_str()) {
            continue;
        }
        match old {
            None if id > cursor => {
                let patch = json!({"op": "append", "id": "messages", "html": html});
                let e = Event::default().event("patch").data(patch.to_string()).id(id.to_string());
                events.push(e);
                cursor = id;
                appended = true;
            }
            None => {}
            Some(_) => {
                let patch = json!({"op": "replace", "id": format!("msg-{id}"), "html": html});
                let e =
                    Event::default().event("patch").data(patch.to_string()).id(cursor.to_string());
                events.push(e);
            }
        }
        live.seen.insert(id, html);
    }
    if appended {
        let remove = json!({"op": "remove", "id": "messages-empty"});
        let e = Event::default().event("patch").data(remove.to_string()).id(cursor.to_string());
        events.push(e);
    }
    live.cursor = Some(cursor);
    Ok(events)
}

/// One message as the `ui::chat` fragment of the feed, with its
/// attachments `meta` and the `agents` its redaction's reminder names.
fn fragment(m: &Message, meta: &[AttachmentMeta], agents: &[AgentName], live: &Live) -> String {
    let thread = if let (Conversation::Room(room), None) = (&live.conv, live.root) {
        Some(LinkView {
            href: format!("/chat/rooms/{}/{}", room.as_str(), m.id.0),
            label: "Reply".to_owned(),
        })
    } else {
        None
    };
    let reminder = render::reminder_for(m, agents);
    let view = render::message(m, meta, thread, &live.back, &reminder);
    ui_chat::message(&view).into_string()
}
