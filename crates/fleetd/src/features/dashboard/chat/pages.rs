//! The `/chat/*` pages (`fleetd/chat.md`, "`/chat/*` pages";
//! `fleetd/dashboard.md`, "Chat (`/chat/*`)"): the DM and room lists, a
//! DM, a room's top-level feed, one thread and the 404 of a room or a
//! thread that is not there. Each is server-rendered HTML from the `ui`
//! components with no script; `dash.js` adds the live stream,
//! Cmd/Ctrl+Enter, a submit without a reload and pasted images.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::AgentName;
use daffy_core::fleet::auth::User;
use daffy_core::fleet::chat::{self, AttachmentMeta, Conversation, Message, MessageId, RoomId};
use daffy_core::fleet::supervision;

use super::render;
use super::store;
use crate::features::auth::Operator;
use crate::features::dashboard::Dash;
use crate::features::dashboard::post::is_local;
use crate::features::dashboard::ui::block;
use crate::features::dashboard::ui::chat::{self as ui_chat, ComposerView, LinkView};
use crate::features::dashboard::ui::control::{self, Button, Input};
use crate::features::dashboard::ui::fields::{self, Form};
use crate::features::dashboard::ui::limits;
use crate::features::dashboard::ui::notice::{self, Line, Look, para};
use crate::features::dashboard::ui::{Html, two_pane};

/// The composer's kept `msg_id`, text and uploaded blob hashes of a
/// refused post, so a retry posts the same message once (O22).
#[derive(Debug, Clone, Default)]
pub(super) struct Kept {
    pub msg_id: String,
    pub text: String,
    pub blobs: Vec<String>,
}

/// `GET /chat`: the DM list, the rooms list with unread counts, and the
/// create-room form.
pub(super) async fn index(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let path = uri.path();
    let who = user.id.clone();
    let loaded = store::read(&d.fleet, move |db| {
        let agents = supervision::agents(db.db())?;
        let mut dms = Vec::new();
        for name in &agents {
            if let Ok(agent) = AgentName::parse(name) {
                let conv = Conversation::Dm(agent.clone());
                let unread = chat::unread_count(db, &who, &conv)?;
                dms.push((agent, unread));
            }
        }
        let mut rooms = Vec::new();
        for room in chat::list_rooms(db)? {
            let members = chat::room_members(db, &room)?;
            let conv = Conversation::Room(room.clone());
            let unread = chat::unread_count(db, &who, &conv)?;
            rooms.push((room, members, unread));
        }
        Ok((agents, dms, rooms))
    })
    .await;
    match loaded {
        Ok((agents, dms, rooms)) => {
            let main = index_main(&agents, &dms, &rooms);
            d.page(&user, &headers, path, StatusCode::OK, "Chat", &main).await
        }
        Err(e) => d.failed(&user, &headers, path, &e).await,
    }
}

/// The `/chat` page's `<main>`: the DM list, the rooms list and the
/// create-room form in the side pane.
fn index_main(
    agents: &[String],
    dms: &[(AgentName, u64)],
    rooms: &[(RoomId, Vec<AgentName>, u64)],
) -> String {
    let mut body = Html::default();
    body.push(&block::h1("Chat"));
    body.push(&block::h2("Direct messages"));
    let items: Vec<Line> = dms
        .iter()
        .map(|(agent, unread)| {
            let href = format!("/chat/dm/{}", agent.as_str());
            let line = Line::new().link(&href, agent.as_str());
            with_badge(line, *unread)
        })
        .collect();
    if items.is_empty() {
        body.push(&para(None, Look::Gray, &Line::new().text("No agents.")));
    } else {
        body.push(&block::list(Some("dms"), items));
    }
    body.push(&block::h2("Rooms"));
    let items: Vec<Line> = rooms
        .iter()
        .map(|(room, members, unread)| {
            let href = format!("/chat/rooms/{}", room.as_str());
            let line = Line::new().link(&href, &format!("#{}", room.as_str()));
            let names: Vec<&str> = members.iter().map(AgentName::as_str).collect();
            let line = if names.is_empty() {
                line
            } else {
                line.text(&format!(" ({})", names.join(", ")))
            };
            with_badge(line, *unread)
        })
        .collect();
    if items.is_empty() {
        body.push(&para(None, Look::Gray, &Line::new().text("No rooms yet.")));
    } else {
        body.push(&block::list(Some("rooms"), items));
    }
    two_pane(&body, &create_room_form(agents)).into_string()
}

/// `line` with `unread`'s badge after it, when there are unread messages.
fn with_badge(line: Line, unread: u64) -> Line {
    if unread == 0 { line } else { line.text(" ").markup(&ui_chat::badge(unread)) }
}

/// The create-room form: the slug, one checkbox a fleet agent, Create.
/// Empty for a read-only operator (`fleetd/auth.md`, "Writes").
fn create_room_form(agents: &[String]) -> Html {
    if !limits::writes() {
        return Html::default();
    }
    let mut body = Html::default();
    body.push(&block::h2("Create a room"));
    let mut controls = Html::default();
    controls.push(&control::labelled("Name", Input::text("slug").size(24).required()));
    controls.push(&Html::text("\n"));
    for name in agents {
        controls.push(&control::labelled(name, Input::checkbox("members", name)));
        controls.push(&Html::text(" "));
    }
    controls.push(&Html::text("\n"));
    controls.push(&Button::new("Create room").strong().submit().html());
    body.push(&fields::post(Some("new-room"), Form::Plain, "/chat/rooms", &controls));
    body
}

/// `GET /chat/dm/<agent>`: one DM.
pub(super) async fn dm(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(agent): Path<String>,
) -> Response {
    let path = uri.path().to_owned();
    let Ok(name) = AgentName::parse(&agent) else {
        let what = format!("there is no agent {agent}.");
        return missing(&d, &user, &headers, &path, &what).await;
    };
    let title = format!("Chat with {}", name.as_str());
    match dm_main(&d, &user, &name, None).await {
        Ok(Some(main)) => d.page(&user, &headers, &path, StatusCode::OK, &title, &main).await,
        Ok(None) => {
            let what = format!("there is no agent {}.", name.as_str());
            missing(&d, &user, &headers, &path, &what).await
        }
        Err(e) => d.failed(&user, &headers, &path, &e).await,
    }
}

/// A DM's `<main>`, or `None` for an agent the fleet does not have.
pub(super) async fn dm_main(
    d: &Dash,
    user: &User,
    name: &AgentName,
    refused: Option<(&ErrorBody, &Kept)>,
) -> Result<Option<String>, ErrorBody> {
    let who = user.id.clone();
    let conv = Conversation::Dm(name.clone());
    let agent = name.clone();
    let loaded = store::read(&d.fleet, move |db| {
        if !store::known_agent(db, &agent)? {
            return Ok(None);
        }
        let messages = store::top_level(db, &conv)?;
        let metas = store::metas_of(db, &messages)?;
        let unread = chat::unread_count(db, &who, &conv)?;
        Ok(Some((messages, metas, unread)))
    })
    .await?;
    let Some((messages, metas, unread)) = loaded else { return Ok(None) };
    let slug = name.as_str();
    let path = format!("/chat/dm/{slug}");
    let blob = format!("{path}/blob");
    let read = format!("{path}/read");
    let agents = [name.clone()];
    let items = items(&messages, &metas, &agents, &path, |_| None);
    let page = Conv {
        title: block::h1(&format!("Chat with {slug}")),
        action: &path,
        blob: &blob,
        read: &read,
        newest: messages.last().map_or(0, |m| m.id.0),
        unread,
        items,
        refused,
        side: Html::default(),
    };
    Ok(Some(conversation_page(&page)))
}

/// `GET /chat/rooms/<room>`: a room's top-level feed and its members.
pub(super) async fn room(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(room): Path<String>,
) -> Response {
    let path = uri.path().to_owned();
    let Ok(slug) = RoomId::parse(&room) else {
        let what = format!("there is no room {room}.");
        return missing(&d, &user, &headers, &path, &what).await;
    };
    match room_main(&d, &user, &slug, None).await {
        Ok(Some(main)) => {
            let title = format!("#{slug}");
            d.page(&user, &headers, &path, StatusCode::OK, &title, &main).await
        }
        Ok(None) => {
            let what = format!("there is no room {}.", slug.as_str());
            missing(&d, &user, &headers, &path, &what).await
        }
        Err(e) => d.failed(&user, &headers, &path, &e).await,
    }
}

/// A room's `<main>`, or `None` for a room that is not there.
pub(super) async fn room_main(
    d: &Dash,
    user: &User,
    room: &RoomId,
    refused: Option<(&ErrorBody, &Kept)>,
) -> Result<Option<String>, ErrorBody> {
    let who = user.id.clone();
    let conv = Conversation::Room(room.clone());
    let here = room.clone();
    let loaded = store::read(&d.fleet, move |db| {
        if !store::room_exists(db, &here)? {
            return Ok(None);
        }
        let messages = store::top_level(db, &conv)?;
        let metas = store::metas_of(db, &messages)?;
        let replies = store::reply_counts(db, &conv)?;
        let members = chat::room_members(db, &here)?;
        let agents = supervision::agents(db.db())?;
        let unread = chat::unread_count(db, &who, &conv)?;
        Ok(Some((messages, metas, replies, members, agents, unread)))
    })
    .await?;
    let Some((messages, metas, replies, members, agents, unread)) = loaded else {
        return Ok(None);
    };
    let slug = room.as_str();
    let path = format!("/chat/rooms/{slug}");
    let blob = format!("{path}/blob");
    let read = format!("{path}/read");
    let items = items(&messages, &metas, &members, &path, |m| {
        let count = replies.get(&m.id.0).copied().unwrap_or(0);
        let label = match count {
            0 => "Reply".to_owned(),
            1 => "1 reply".to_owned(),
            n => format!("{n} replies"),
        };
        Some(LinkView { href: format!("/chat/rooms/{slug}/{}", m.id.0), label })
    });
    let crumb = Line::new().link("/chat", "Chat").text(" / ").bold(&format!("#{slug}"));
    let title = block::title(&crumb);
    let page = Conv {
        title,
        action: &path,
        blob: &blob,
        read: &read,
        newest: messages.last().map_or(0, |m| m.id.0),
        unread,
        items,
        refused,
        side: members_pane(room, &members, &agents),
    };
    Ok(Some(conversation_page(&page)))
}

/// `GET /chat/rooms/<room>/<thread>`: one thread of a room.
pub(super) async fn thread(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path((room, thread)): Path<(String, String)>,
) -> Response {
    let path = uri.path().to_owned();
    let (Ok(slug), Ok(root)) = (RoomId::parse(&room), thread.parse::<i64>()) else {
        let what = format!("there is no thread {thread} in #{room}.");
        return missing(&d, &user, &headers, &path, &what).await;
    };
    match thread_main(&d, &user, &slug, root, None).await {
        Ok(Some(main)) => {
            let title = format!("#{slug} thread {root}");
            d.page(&user, &headers, &path, StatusCode::OK, &title, &main).await
        }
        Ok(None) => {
            let what = format!("there is no thread {root} in #{}.", slug.as_str());
            missing(&d, &user, &headers, &path, &what).await
        }
        Err(e) => d.failed(&user, &headers, &path, &e).await,
    }
}

/// A thread's `<main>`, or `None` for a room or a thread that is not
/// there.
pub(super) async fn thread_main(
    d: &Dash,
    user: &User,
    room: &RoomId,
    root: i64,
    refused: Option<(&ErrorBody, &Kept)>,
) -> Result<Option<String>, ErrorBody> {
    let who = user.id.clone();
    let conv = Conversation::Room(room.clone());
    let here = room.clone();
    let root_id = MessageId(root);
    let loaded = store::read(&d.fleet, move |db| {
        if !store::room_exists(db, &here)? {
            return Ok(None);
        }
        let Some(top) = chat::get_message(db, root_id)? else { return Ok(None) };
        if top.conversation != conv || top.thread.is_some() {
            return Ok(None);
        }
        let mut messages = vec![top];
        messages.extend(store::replies(db, &conv, root_id)?);
        let metas = store::metas_of(db, &messages)?;
        let members = chat::room_members(db, &here)?;
        let unread = chat::unread_count(db, &who, &conv)?;
        Ok(Some((messages, metas, members, unread)))
    })
    .await?;
    let Some((messages, metas, members, unread)) = loaded else { return Ok(None) };
    let slug = room.as_str();
    let room_path = format!("/chat/rooms/{slug}");
    let path = format!("{room_path}/{root}");
    let blob = format!("{room_path}/blob");
    let read = format!("{room_path}/read");
    let items = items(&messages, &metas, &members, &path, |_| None);
    let title = block::title(
        &Line::new()
            .link("/chat", "Chat")
            .text(" / ")
            .link(&room_path, &format!("#{slug}"))
            .text(" / ")
            .bold(&format!("thread {root}")),
    );
    let page = Conv {
        title,
        action: &path,
        blob: &blob,
        read: &read,
        newest: messages.last().map_or(root, |m| m.id.0),
        unread,
        items,
        refused,
        side: Html::default(),
    };
    Ok(Some(conversation_page(&page)))
}

/// The 404 page of a room or a thread that is not there: what is missing,
/// and every room.
pub(super) async fn missing(
    d: &Dash,
    user: &User,
    headers: &HeaderMap,
    path: &str,
    what: &str,
) -> Response {
    let rooms = match store::read(&d.fleet, chat::list_rooms).await {
        Ok(rooms) => rooms,
        Err(e) => return d.failed(user, headers, path, &e).await,
    };
    let mut main = block::h1("Not found").into_string();
    main.push_str(notice::alert(None, &Line::new().text(what)).as_str());
    main.push_str(block::h2("Rooms").as_str());
    if rooms.is_empty() {
        main.push_str(para(None, Look::Gray, &Line::new().text("No rooms.")).as_str());
    } else {
        let items = rooms.iter().map(|room| {
            let slug = room.as_str();
            Line::new().link(&format!("/chat/rooms/{slug}"), &format!("#{slug}"))
        });
        main.push_str(block::list(Some("room-list"), items).as_str());
    }
    d.page(user, headers, path, StatusCode::NOT_FOUND, "Not found", &main).await
}

/// The parts of a conversation page's `<main>`.
struct Conv<'a> {
    title: Html,
    /// Where the composer posts: also the page's path, a redaction
    /// form's `back`.
    action: &'a str,
    /// Where a pasted image uploads.
    blob: &'a str,
    /// Where a read cursor posts.
    read: &'a str,
    /// The newest message in the feed (0 when none).
    newest: i64,
    unread: u64,
    items: Vec<Html>,
    refused: Option<(&'a ErrorBody, &'a Kept)>,
    side: Html,
}

/// A conversation page: the title, a refused post's error box, the unread
/// line and its Mark read form (with no script), the feed, the read
/// marker, the composer, and the side pane when there is one.
fn conversation_page(c: &Conv<'_>) -> String {
    let mut main = Html::default();
    main.push(&c.title);
    if let Some((e, _)) = c.refused {
        main.push(&notice::error(e));
    }
    if c.unread > 0 {
        let line = Line::new().text("Unread: ").markup(&ui_chat::badge(c.unread));
        main.push(&para(None, Look::Gray, &line));
        let button = Button::new("Mark read").submit().html();
        let controls = Input::hidden("through", c.newest).html().then(&button);
        main.push(&fields::post(Some("mark-read"), Form::Action, c.read, &controls));
    }
    main.push(&ui_chat::feed(c.newest, &c.items));
    main.push(&ui_chat::read_marker(c.read, c.newest));
    let (msg_id, text, hashes) = match c.refused.map(|(_, k)| k) {
        Some(k) => (k.msg_id.clone(), k.text.clone(), k.blobs.clone()),
        None => (super::msg_id(), String::new(), Vec::new()),
    };
    let composer = ComposerView {
        action: c.action.to_owned(),
        blob: c.blob.to_owned(),
        msg_id,
        text,
        hashes,
    };
    main.push(&ui_chat::composer(&composer));
    two_pane(&main, &c.side).into_string()
}

/// Each message of `messages` as the `ui::chat` fragment of a feed, with
/// its attachments `metas`, the `agents` a redaction's reminder names,
/// `back` the redaction form's return path and `thread` its thread link.
fn items(
    messages: &[Message],
    metas: &[Vec<AttachmentMeta>],
    agents: &[AgentName],
    back: &str,
    thread: impl Fn(&Message) -> Option<LinkView>,
) -> Vec<Html> {
    messages
        .iter()
        .zip(metas)
        .map(|(m, meta)| {
            let reminder = render::reminder_for(m, agents);
            ui_chat::message(&render::message(m, meta, thread(m), back, &reminder))
        })
        .collect()
}

/// A room's side pane: its members, and the form that sets them for a
/// writer; a read-only operator sees the list alone.
fn members_pane(room: &RoomId, members: &[AgentName], agents: &[String]) -> Html {
    let mut pane = Html::default();
    pane.push(&block::h2("Members"));
    if limits::writes() {
        let mut controls = Html::default();
        for name in agents {
            let on = members.iter().any(|m| m.as_str() == name.as_str());
            controls.push(&control::labelled(name, Input::checkbox("members", name).checked(on)));
            controls.push(&Html::text(" "));
        }
        controls.push(&Button::new("Save members").strong().submit().html());
        let action = format!("/chat/rooms/{}/members", room.as_str());
        pane.push(&fields::post(Some("room-members"), Form::Plain, &action, &controls));
    } else {
        let items: Vec<Line> = members
            .iter()
            .map(|m| Line::new().link(&format!("/chat/dm/{}", m.as_str()), m.as_str()))
            .collect();
        pane.push(&block::list(Some("members"), items));
    }
    pane
}

/// The page a redaction form returns to: its `back` field when it is a
/// path of this origin, else `/chat`.
pub(super) fn back_or_chat(back: &str) -> String {
    if is_local(back) { back.to_owned() } else { "/chat".to_owned() }
}
