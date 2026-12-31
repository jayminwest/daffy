//! The `/chat/*` workspace shell, directory cards, and conversation headers
//! (`daffy-7aad04`), kept separate from message/composer builders so each file
//! stays comfortably under the file-size budget.

use std::fmt::Write as _;

use super::Html;
use super::chat::{badge, initials, sender_hue};
use super::notice::{self, Line, Look};
use crate::html::escape;

/// One row in the `/chat` directory DM card (`daffy-7aad04`).
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) struct DirDmView {
    pub slug: String,
    pub unread: u64,
}

/// One row in the `/chat` directory Rooms card (`daffy-7aad04`).
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) struct DirRoomView {
    pub slug: String,
    pub members: String,
    pub unread: u64,
}

/// Inputs for the full `/chat/*` conversation workspace shell.
pub(in crate::features::dashboard) struct PageView<'a> {
    pub has_side: bool,
    pub nav: &'a Html,
    pub header: &'a Html,
    pub unread_bar: Option<&'a Html>,
    pub error: Option<&'a Html>,
    pub feed: &'a Html,
    pub read_marker: &'a Html,
    pub composer: &'a Html,
    pub side: &'a Html,
}

/// Wraps the create-room form's name field row.
pub(in crate::features::dashboard) fn form_row(inner: &Html) -> Html {
    Html(format!("<div class=\"chat-form-row\">{}</div>\n", inner.as_str()))
}

/// Wraps the create-room form's member checkbox list.
pub(in crate::features::dashboard) fn member_checks(inner: &Html) -> Html {
    Html(format!("<div class=\"chat-member-checks\">{}</div>\n", inner.as_str()))
}

/// Wraps the room side pane's member checkbox list.
pub(in crate::features::dashboard) fn member_list(inner: &Html) -> Html {
    Html(format!("<div class=\"chat-member-list\">{}</div>\n", inner.as_str()))
}

/// Renders the `/chat` directory `<main>` shell.
pub(in crate::features::dashboard) fn directory_page(
    nav: &Html,
    dms: &[DirDmView],
    rooms: &[DirRoomView],
    create_form: &Html,
) -> Html {
    let mut out = String::from("<div class=\"chat-shell\">\n");
    out.push_str(nav.as_str());
    out.push_str(
        "<section class=\"chat-main\">\n\
         <header class=\"chat-head\"><div class=\"chat-head-id\">\
         <div><h1 class=\"chat-head-title\">Chat</h1>\
         <span class=\"chat-head-sub\">Direct messages and multi-agent rooms</span>\
         </div></div></header>\n<div class=\"chat-index-body\">\n\
         <div class=\"chat-dir-grid\">\n",
    );
    write_dir_dms(&mut out, dms);
    write_dir_rooms(&mut out, rooms);
    out.push_str("</div>\n");
    if !create_form.as_str().is_empty() {
        out.push_str("<section class=\"chat-card chat-create-card\">\n");
        out.push_str(create_form.as_str());
        out.push_str("</section>\n");
    }
    out.push_str("</div>\n</section>\n</div>\n");
    Html(out)
}

fn write_dir_dms(out: &mut String, dms: &[DirDmView]) {
    out.push_str("<section class=\"chat-card\">\n<h2>Direct messages</h2>\n");
    if dms.is_empty() {
        out.push_str(notice::para(None, Look::Gray, &Line::new().text("No agents.")).as_str());
    } else {
        out.push_str("<ul id=\"dms\" class=\"chat-dir-list\">\n");
        for dm in dms {
            let slug = escape(&dm.slug);
            let hue = sender_hue(&dm.slug);
            let av = escape(&initials(&dm.slug));
            let _ = write!(
                out,
                "<li class=\"chat-dir-row\"><span class=\"chat-nav-av\" data-hue=\"{hue}\">{av}</span>\
                 <a href=\"/chat/dm/{slug}\">{slug}</a>",
            );
            if dm.unread > 0 {
                let _ = write!(out, " {}", badge(dm.unread).as_str());
            }
            out.push_str("</li>\n");
        }
        out.push_str("</ul>\n");
    }
    out.push_str("</section>\n");
}

fn write_dir_rooms(out: &mut String, rooms: &[DirRoomView]) {
    out.push_str("<section class=\"chat-card\">\n<h2>Rooms</h2>\n");
    if rooms.is_empty() {
        out.push_str(notice::para(None, Look::Gray, &Line::new().text("No rooms yet.")).as_str());
    } else {
        out.push_str("<ul id=\"rooms\" class=\"chat-dir-list\">\n");
        for room in rooms {
            let slug = escape(&room.slug);
            let _ = write!(
                out,
                "<li class=\"chat-dir-row\"><span class=\"chat-nav-hash\">#</span>\
                 <a href=\"/chat/rooms/{slug}\">#{slug}</a>",
            );
            if !room.members.is_empty() {
                let members = escape(&room.members);
                let _ = write!(out, " <span class=\"chat-dir-sub\">({members})</span>");
            }
            if room.unread > 0 {
                let _ = write!(out, " {}", badge(room.unread).as_str());
            }
            out.push_str("</li>\n");
        }
        out.push_str("</ul>\n");
    }
    out.push_str("</section>\n");
}

/// Renders the DM conversation header identity block.
pub(in crate::features::dashboard) fn dm_head(slug: &str) -> Html {
    let name = escape(slug);
    Html(format!(
        "<div class=\"chat-head-id\">\
         <span class=\"chat-nav-av lg\" data-hue=\"{}\">{}</span>\
         <div><h1 class=\"chat-head-title\">{name}</h1>\
         <span class=\"chat-head-sub\">Direct message</span></div></div>",
        sender_hue(slug),
        escape(&initials(slug)),
    ))
}

/// Renders a room conversation header identity block.
pub(in crate::features::dashboard) fn room_head(slug: &str, subtitle: &str) -> Html {
    Html(format!(
        "<div class=\"chat-head-id\">\
         <span class=\"chat-head-hash\">#</span>\
         <div><h1 class=\"chat-head-title\">{}</h1>\
         <span class=\"chat-head-sub\">{}</span></div></div>",
        escape(slug),
        escape(subtitle),
    ))
}

/// Renders a thread conversation header identity block.
pub(in crate::features::dashboard) fn thread_head(
    slug: &str,
    room_path: &str,
    top_id: i64,
) -> Html {
    let name = escape(slug);
    let back = escape(room_path);
    Html(format!(
        "<div class=\"chat-head-id\">\
         <a class=\"chat-back-link\" href=\"{back}\">&larr; #{name}</a>\
         <div><h1 class=\"chat-head-title\">Thread</h1>\
         <span class=\"chat-head-sub\">Message #{top_id} in #{name}</span></div></div>",
    ))
}

/// Renders a conversation `<main>` shell (DM, room, or thread).
pub(in crate::features::dashboard) fn conversation_page(v: &PageView<'_>) -> Html {
    let shell_cls = if v.has_side { "chat-shell has-side" } else { "chat-shell" };
    let mut out = format!("<div class=\"{shell_cls}\">\n{}", v.nav.as_str());
    out.push_str("<section class=\"chat-main\">\n<header class=\"chat-head\">");
    out.push_str(v.header.as_str());
    if let Some(actions) = v.unread_bar {
        out.push_str("<div class=\"chat-head-actions\">");
        out.push_str(actions.as_str());
        out.push_str("</div>");
    }
    out.push_str("</header>\n");
    if let Some(err) = v.error {
        out.push_str("<div class=\"chat-error-banner\">");
        out.push_str(err.as_str());
        out.push_str("</div>\n");
    }
    out.push_str(v.feed.as_str());
    out.push_str(v.read_marker.as_str());
    out.push_str(v.composer.as_str());
    out.push_str("</section>\n");
    if v.has_side {
        out.push_str("<aside class=\"chat-side\" aria-label=\"Room members\">");
        out.push_str(v.side.as_str());
        out.push_str("</aside>\n");
    }
    out.push_str("</div>\n");
    Html(out)
}
