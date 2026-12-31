//! The `/chat/*` pages (`fleetd/chat.md`, "`/chat/*` pages";
//! `fleetd/dashboard.md`, "Chat (`/chat/*`)"; `daffy-7aad04`): a Slack-style
//! workspace shell with a persistent DM/room sidebar (collapsible drawer on
//! mobile), sticky conversation header, scrollable message feed, optional
//! right members pane, thread root divider, and elevated bottom composer.
//! Every part renders cleanly as HTML with zero script; `dash.js` adds the
//! live stream, auto-scroll, auto-grow composer, Cmd/Ctrl+Enter, submit
//! without reload, and pasted images.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::AgentName;
use daffy_core::fleet::auth::User;
use daffy_core::fleet::chat::{self, AttachmentMeta, Conversation, Message, MessageId, RoomId};
use daffy_core::fleet::supervision;

use super::render;
use super::sidebar::{self, Directory};
use super::store;
use crate::features::auth::Operator;
use crate::features::dashboard::Dash;
use crate::features::dashboard::post::is_local;
use crate::features::dashboard::ui::Html;
use crate::features::dashboard::ui::block;
use crate::features::dashboard::ui::chat::{self as ui_chat, ComposerView, LinkView};
use crate::features::dashboard::ui::control::{self, Button, Input};
use crate::features::dashboard::ui::fields::{self, Form};
use crate::features::dashboard::ui::limits;
use crate::features::dashboard::ui::notice::{self, Line, Look, para};
use crate::html::escape;

/// The composer's kept `msg_id`, text and uploaded blob hashes of a
/// refused post, so a retry posts the same message once (O22).
#[derive(Debug, Clone, Default)]
pub(super) struct Kept {
    pub msg_id: String,
    pub text: String,
    pub blobs: Vec<String>,
}

/// `GET /chat`: the directory shell with DM/room cards and create-room form.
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
        let dir = sidebar::load(db, &who)?;
        Ok((agents, dir))
    })
    .await;
    match loaded {
        Ok((agents, dir)) => {
            let main = super::directory::render(&agents, &dir);
            d.page(&user, &headers, path, StatusCode::OK, "Chat", &main).await
        }
        Err(e) => d.failed(&user, &headers, path, &e).await,
    }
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
        let dir = sidebar::load(db, &who)?;
        Ok(Some((messages, metas, unread, dir)))
    })
    .await?;
    let Some((messages, metas, unread, dir)) = loaded else { return Ok(None) };
    let slug = name.as_str();
    let path = format!("/chat/dm/{slug}");
    let blob = format!("{path}/blob");
    let read = format!("{path}/read");
    let agents = [name.clone()];
    let items = items(&messages, &metas, &agents, &path, false, |_| None);
    let head = format!(
        "<div class=\"chat-head-id\">\
         <span class=\"chat-nav-av lg\" data-hue=\"{}\">{}</span>\
         <div><h1 class=\"chat-head-title\">{}</h1>\
         <span class=\"chat-head-sub\">Direct message</span></div></div>",
        ui_chat::sender_hue(slug),
        escape(&ui_chat::initials(slug)),
        escape(slug),
    );
    let page = Conv {
        dir: &dir,
        active_label: slug,
        head_html: head,
        action: &path,
        blob: &blob,
        read: &read,
        newest: messages.last().map_or(0, |m| m.id.0),
        unread,
        items,
        empty_hint: format!("Start a direct message with {slug}."),
        placeholder: format!("Message {slug}"),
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
        let dir = sidebar::load(db, &who)?;
        Ok(Some((messages, metas, replies, members, agents, unread, dir)))
    })
    .await?;
    let Some((messages, metas, replies, members, agents, unread, dir)) = loaded else {
        return Ok(None);
    };
    let slug = room.as_str();
    let path = format!("/chat/rooms/{slug}");
    let blob = format!("{path}/blob");
    let read = format!("{path}/read");
    let items = items(&messages, &metas, &members, &path, false, |m| {
        let count = replies.get(&m.id.0).copied().unwrap_or(0);
        let label = match count {
            0 => "Reply".to_owned(),
            1 => "1 reply".to_owned(),
            n => format!("{n} replies"),
        };
        Some(LinkView { href: format!("/chat/rooms/{slug}/{}", m.id.0), label })
    });
    let sub = match members.len() {
        0 => "No members".to_owned(),
        1 => format!("1 member ({})", members[0].as_str()),
        n => format!("{n} members"),
    };
    let head = format!(
        "<div class=\"chat-head-id\">\
         <span class=\"chat-head-hash\">#</span>\
         <div><h1 class=\"chat-head-title\">{}</h1>\
         <span class=\"chat-head-sub\">{}</span></div></div>",
        escape(slug),
        escape(&sub),
    );
    let page = Conv {
        dir: &dir,
        active_label: &format!("#{slug}"),
        head_html: head,
        action: &path,
        blob: &blob,
        read: &read,
        newest: messages.last().map_or(0, |m| m.id.0),
        unread,
        items,
        empty_hint: format!("Say hello to #{slug}."),
        placeholder: format!("Message #{slug}"),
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
    let (Ok(slug), Ok(top_id)) = (RoomId::parse(&room), thread.parse::<i64>()) else {
        let what = format!("there is no thread {thread} in #{room}.");
        return missing(&d, &user, &headers, &path, &what).await;
    };
    match thread_main(&d, &user, &slug, top_id, None).await {
        Ok(Some(main)) => {
            let title = format!("#{slug} thread {top_id}");
            d.page(&user, &headers, &path, StatusCode::OK, &title, &main).await
        }
        Ok(None) => {
            let what = format!("there is no thread {top_id} in #{}.", slug.as_str());
            missing(&d, &user, &headers, &path, &what).await
        }
        Err(e) => d.failed(&user, &headers, &path, &e).await,
    }
}

/// A thread's `<main>`, or `None` for a room or a thread that is not there.
pub(super) async fn thread_main(
    d: &Dash,
    user: &User,
    room: &RoomId,
    top_id: i64,
    refused: Option<(&ErrorBody, &Kept)>,
) -> Result<Option<String>, ErrorBody> {
    let who = user.id.clone();
    let conv = Conversation::Room(room.clone());
    let here = room.clone();
    let root_id = MessageId(top_id);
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
        let dir = sidebar::load(db, &who)?;
        Ok(Some((messages, metas, members, unread, dir)))
    })
    .await?;
    let Some((messages, metas, members, unread, dir)) = loaded else { return Ok(None) };
    let slug = room.as_str();
    let room_path = format!("/chat/rooms/{slug}");
    let path = format!("{room_path}/{top_id}");
    let blob = format!("{room_path}/blob");
    let read = format!("{room_path}/read");
    let items = items(&messages, &metas, &members, &path, true, |_| None);
    let head = format!(
        "<div class=\"chat-head-id\">\
         <a class=\"chat-back-link\" href=\"{room_path}\">&larr; #{}</a>\
         <div><h1 class=\"chat-head-title\">Thread</h1>\
         <span class=\"chat-head-sub\">Message #{top_id} in #{}</span></div></div>",
        escape(slug),
        escape(slug),
    );
    let page = Conv {
        dir: &dir,
        active_label: &format!("#{slug} · thread"),
        head_html: head,
        action: &path,
        blob: &blob,
        read: &read,
        newest: messages.last().map_or(top_id, |m| m.id.0),
        unread,
        items,
        empty_hint: "No replies yet.".to_owned(),
        placeholder: format!("Reply in thread #{top_id}"),
        refused,
        side: Html::default(),
    };
    Ok(Some(conversation_page(&page)))
}

/// The 404 page of a room or a thread that is not there.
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

struct Conv<'a> {
    dir: &'a Directory,
    active_label: &'a str,
    head_html: String,
    action: &'a str,
    blob: &'a str,
    read: &'a str,
    newest: i64,
    unread: u64,
    items: Vec<Html>,
    empty_hint: String,
    placeholder: String,
    refused: Option<(&'a ErrorBody, &'a Kept)>,
    side: Html,
}

fn conversation_page(c: &Conv<'_>) -> String {
    let has_side = !c.side.as_str().is_empty();
    let shell_cls = if has_side { "chat-shell has-side" } else { "chat-shell" };
    let nav = sidebar::render(c.dir, c.action, c.active_label);
    let mut out = format!("<div class=\"{shell_cls}\">\n{}", nav.as_str());
    out.push_str("<section class=\"chat-main\">\n<header class=\"chat-head\">");
    out.push_str(&c.head_html);
    if c.unread > 0 {
        let line = Line::new().text("Unread: ").markup(&ui_chat::badge(c.unread));
        out.push_str("<div class=\"chat-head-actions\">");
        out.push_str(para(None, Look::Gray, &line).as_str());
        let button = Button::new("Mark read").submit().html();
        let controls = Input::hidden("through", c.newest).html().then(&button);
        out.push_str(fields::post(Some("mark-read"), Form::Action, c.read, &controls).as_str());
        out.push_str("</div>");
    }
    out.push_str("</header>\n");
    if let Some((e, _)) = c.refused {
        out.push_str("<div class=\"chat-error-banner\">");
        out.push_str(notice::error(e).as_str());
        out.push_str("</div>\n");
    }
    out.push_str(ui_chat::feed(c.newest, &c.empty_hint, &c.items).as_str());
    out.push_str(ui_chat::read_marker(c.read, c.newest).as_str());
    let (msg_id, text, hashes) = if let Some((_, k)) = c.refused {
        (k.msg_id.clone(), k.text.clone(), k.blobs.clone())
    } else {
        (super::msg_id(), String::new(), Vec::new())
    };
    let composer = ComposerView {
        action: c.action.to_owned(),
        blob: c.blob.to_owned(),
        msg_id,
        text,
        hashes,
        placeholder: c.placeholder.clone(),
    };
    out.push_str(ui_chat::composer(&composer).as_str());
    out.push_str("</section>\n");
    if has_side {
        out.push_str("<aside class=\"chat-side\" aria-label=\"Room members\">");
        out.push_str(c.side.as_str());
        out.push_str("</aside>\n");
    }
    out.push_str("</div>\n");
    out
}

fn items(
    messages: &[Message],
    metas: &[Vec<AttachmentMeta>],
    agents: &[AgentName],
    back: &str,
    mark_root: bool,
    thread: impl Fn(&Message) -> Option<LinkView>,
) -> Vec<Html> {
    messages
        .iter()
        .zip(metas)
        .enumerate()
        .map(|(i, (m, meta))| {
            let reminder = render::reminder_for(m, agents);
            let mut view = render::message(m, meta, thread(m), back, &reminder);
            view.is_root = mark_root && i == 0;
            ui_chat::message(&view)
        })
        .collect()
}

/// A room's side pane: its members, and the form that sets them for a writer.
fn members_pane(room: &RoomId, members: &[AgentName], agents: &[String]) -> Html {
    let mut pane = Html::default();
    pane.push(&block::h2("Members"));
    if limits::writes() {
        let mut controls = Html::default();
        controls.push(&Html(String::from("<div class=\"chat-member-list\">")));
        for name in agents {
            let on = members.iter().any(|m| m.as_str() == name.as_str());
            controls.push(&control::labelled(name, Input::checkbox("members", name).checked(on)));
        }
        controls.push(&Html(String::from("</div>\n")));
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
