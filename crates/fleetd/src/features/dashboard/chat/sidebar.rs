//! The `/chat/*` workspace sidebar (`daffy-7aad04`): every DM and room
//! with unread counts and active highlight, plus a compact mobile switcher
//! drawer (`<details>` — works with zero script).

use std::fmt::Write as _;

use daffy_core::fleet::chat::{self, Conversation, RoomId};
use daffy_core::fleet::{AgentName, FleetDb, FleetError, supervision};

use crate::features::dashboard::ui::Html;
use crate::features::dashboard::ui::chat::{self as ui_chat, initials, sender_hue};
use crate::html::escape;

/// Sidebar directory snapshot loaded in one read transaction.
#[derive(Debug, Clone)]
pub(super) struct Directory {
    pub dms: Vec<(AgentName, u64)>,
    pub rooms: Vec<(RoomId, Vec<AgentName>, u64)>,
}

/// Loads all fleet DMs and rooms with `who`'s unread counts.
pub(super) fn load(db: &FleetDb, who: &str) -> Result<Directory, FleetError> {
    let agents = supervision::agents(db.db())?;
    let mut dms = Vec::with_capacity(agents.len());
    for name in &agents {
        if let Ok(agent) = AgentName::parse(name) {
            let unread = chat::unread_count(db, who, &Conversation::Dm(agent.clone()))?;
            dms.push((agent, unread));
        }
    }
    let raw_rooms = chat::list_rooms(db)?;
    let mut rooms = Vec::with_capacity(raw_rooms.len());
    for room in raw_rooms {
        let members = chat::room_members(db, &room)?;
        let unread = chat::unread_count(db, who, &Conversation::Room(room.clone()))?;
        rooms.push((room, members, unread));
    }
    Ok(Directory { dms, rooms })
}

/// Renders the desktop `<aside class="chat-nav">` and a compact mobile
/// `<details class="chat-switcher">` wrapping the same navigation rows.
pub(super) fn render(dir: &Directory, active: &str, active_label: &str) -> Html {
    let rows = lists(dir, active);
    let mut out = String::new();
    let _ = write!(
        out,
        "<aside class=\"chat-nav\" aria-label=\"Conversations\">\n\
           <div class=\"chat-nav-head\">\n\
             <a class=\"chat-nav-brand\" href=\"/chat\">Chat</a>\n\
             <a class=\"chat-nav-new\" href=\"/chat#new-room\" title=\"Create a room\">+ Room</a>\n\
           </div>\n\
           {rows}\n\
         </aside>\n\
         <details class=\"chat-switcher\">\n\
           <summary><span class=\"chat-switcher-cur\">{}</span>\
           <span class=\"chat-switcher-hint\">Switch</span></summary>\n\
           <div class=\"chat-switcher-panel\">{rows}</div>\n\
         </details>\n",
        escape(active_label),
    );
    Html(out)
}

fn lists(dir: &Directory, active: &str) -> String {
    let mut out = String::new();
    out.push_str(
        "<div class=\"chat-nav-sec\">\n<div class=\"chat-nav-title\">Direct messages</div>\n\
         <ul class=\"chat-nav-list\">\n",
    );
    if dir.dms.is_empty() {
        out.push_str("<li class=\"chat-nav-empty\">No agents</li>\n");
    } else {
        for (agent, unread) in &dir.dms {
            let slug = agent.as_str();
            let href = format!("/chat/dm/{slug}");
            let cur = active == href;
            let cls = row_class(cur, *unread);
            let aria = if cur { " aria-current=\"page\"" } else { "" };
            let badge = if *unread > 0 {
                format!(" {}", ui_chat::badge(*unread).as_str())
            } else {
                String::new()
            };
            let _ = writeln!(
                out,
                "<li class=\"{cls}\"{aria}><span class=\"chat-nav-av\" data-hue=\"{}\">{}</span>\
                 <a href=\"{href}\">{}</a>{badge}</li>",
                sender_hue(slug),
                escape(&initials(slug)),
                escape(slug),
            );
        }
    }
    out.push_str("</ul>\n</div>\n");
    out.push_str(
        "<div class=\"chat-nav-sec\">\n<div class=\"chat-nav-title\">Rooms</div>\n\
         <ul class=\"chat-nav-list\">\n",
    );
    if dir.rooms.is_empty() {
        out.push_str("<li class=\"chat-nav-empty\">No rooms yet</li>\n");
    } else {
        for (room, members, unread) in &dir.rooms {
            let slug = room.as_str();
            let href = format!("/chat/rooms/{slug}");
            let cur = active == href || active.starts_with(&format!("{href}/"));
            let cls = row_class(cur, *unread);
            let aria = if cur { " aria-current=\"page\"" } else { "" };
            let tip = if members.is_empty() {
                "No members".to_owned()
            } else {
                let names: Vec<&str> = members.iter().map(AgentName::as_str).collect();
                format!("Members: {}", names.join(", "))
            };
            let badge = if *unread > 0 {
                format!(" {}", ui_chat::badge(*unread).as_str())
            } else {
                String::new()
            };
            let _ = writeln!(
                out,
                "<li class=\"{cls}\"{aria} title=\"{}\"><span class=\"chat-nav-hash\">#</span>\
                 <a href=\"{href}\">{}</a>{badge}</li>",
                escape(&tip),
                escape(slug),
            );
        }
    }
    out.push_str("</ul>\n</div>\n");
    out
}

fn row_class(cur: bool, unread: u64) -> &'static str {
    match (cur, unread > 0) {
        (true, true) => "chat-nav-item active unread",
        (true, false) => "chat-nav-item active",
        (false, true) => "chat-nav-item unread",
        (false, false) => "chat-nav-item",
    }
}
