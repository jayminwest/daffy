//! The `/chat/*` workspace sidebar (`daffy-7aad04`): every DM and room
//! with unread counts and active highlight, plus a compact mobile switcher
//! drawer (`<details>` — works with zero script).

use daffy_core::fleet::chat::{self, Conversation, RoomId};
use daffy_core::fleet::{AgentName, FleetDb, FleetError, supervision};

use crate::features::dashboard::ui::Html;
use crate::features::dashboard::ui::chat::{self as ui_chat, NavItem, initials, sender_hue};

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

/// Renders the desktop sidebar and mobile switcher through `ui::chat`.
pub(super) fn render(dir: &Directory, active: &str, active_label: &str) -> Html {
    let dms: Vec<NavItem> = dir
        .dms
        .iter()
        .map(|(agent, unread)| {
            let slug = agent.as_str();
            let href = format!("/chat/dm/{slug}");
            NavItem {
                active: active == href,
                href,
                label: slug.to_owned(),
                initials: Some(initials(slug)),
                hue: sender_hue(slug),
                unread: *unread,
                title: None,
            }
        })
        .collect();
    let rooms: Vec<NavItem> = dir
        .rooms
        .iter()
        .map(|(room, members, unread)| {
            let slug = room.as_str();
            let href = format!("/chat/rooms/{slug}");
            let cur = active == href || active.starts_with(&format!("{href}/"));
            let title = if members.is_empty() {
                "No members".to_owned()
            } else {
                let names: Vec<&str> = members.iter().map(AgentName::as_str).collect();
                format!("Members: {}", names.join(", "))
            };
            NavItem {
                active: cur,
                href,
                label: slug.to_owned(),
                initials: None,
                hue: 0,
                unread: *unread,
                title: Some(title),
            }
        })
        .collect();
    ui_chat::nav_shell(active_label, &dms, &rooms)
}
