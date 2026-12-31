//! The `/chat` directory view (`daffy-7aad04`): DM and room cards inside
//! the workspace shell, plus the create-room form for writers.

use daffy_core::fleet::AgentName;

use super::sidebar::{self, Directory};
use crate::features::dashboard::ui::Html;
use crate::features::dashboard::ui::block;
use crate::features::dashboard::ui::chat as ui_chat;
use crate::features::dashboard::ui::control::{self, Button, Input};
use crate::features::dashboard::ui::fields::{self, Form};
use crate::features::dashboard::ui::limits;
use crate::features::dashboard::ui::notice::{Line, Look, para};
use crate::html::escape;

/// Renders the `/chat` directory `<main>`.
pub(super) fn render(agents: &[String], dir: &Directory) -> String {
    let nav = sidebar::render(dir, "/chat", "All conversations");
    let mut main = String::from("<div class=\"chat-shell\">\n");
    main.push_str(nav.as_str());
    main.push_str("<section class=\"chat-main chat-index\">\n");
    main.push_str(
        "<header class=\"chat-head\"><div class=\"chat-head-id\">\
         <div><h1 class=\"chat-head-title\">Chat</h1>\
         <span class=\"chat-head-sub\">Direct messages and multi-agent rooms</span>\
         </div></div></header>\n<div class=\"chat-index-body\">\n\
         <div class=\"chat-dir-grid\">\n",
    );
    main.push_str(&dm_card(dir));
    main.push_str(&rooms_card(dir));
    main.push_str("</div>\n");
    let form = create_room_form(agents);
    if !form.as_str().is_empty() {
        main.push_str("<section class=\"chat-card chat-create-card\">\n");
        main.push_str(form.as_str());
        main.push_str("</section>\n");
    }
    main.push_str("</div>\n</section>\n</div>\n");
    main
}

fn dm_card(dir: &Directory) -> String {
    let mut out = String::from("<section class=\"chat-card\">\n<h2>Direct messages</h2>\n");
    if dir.dms.is_empty() {
        out.push_str(para(None, Look::Gray, &Line::new().text("No agents.")).as_str());
    } else {
        out.push_str("<ul id=\"dms\" class=\"chat-dir-list\">\n");
        for (agent, unread) in &dir.dms {
            let slug = agent.as_str();
            let badge = if *unread > 0 {
                format!(" {}", ui_chat::badge(*unread).as_str())
            } else {
                String::new()
            };
            out.push_str(&format!(
                "<li class=\"chat-dir-row\"><span class=\"chat-nav-av\" data-hue=\"{}\">{}</span>\
                 <a href=\"/chat/dm/{slug}\">{slug}</a>{badge}</li>\n",
                ui_chat::sender_hue(slug),
                escape(&ui_chat::initials(slug)),
            ));
        }
        out.push_str("</ul>\n");
    }
    out.push_str("</section>\n");
    out
}

fn rooms_card(dir: &Directory) -> String {
    let mut out = String::from("<section class=\"chat-card\">\n<h2>Rooms</h2>\n");
    if dir.rooms.is_empty() {
        out.push_str(para(None, Look::Gray, &Line::new().text("No rooms yet.")).as_str());
    } else {
        out.push_str("<ul id=\"rooms\" class=\"chat-dir-list\">\n");
        for (room, members, unread) in &dir.rooms {
            let slug = room.as_str();
            let names: Vec<&str> = members.iter().map(AgentName::as_str).collect();
            let sub = if names.is_empty() {
                String::new()
            } else {
                format!(" <span class=\"chat-dir-sub\">({})</span>", escape(&names.join(", ")))
            };
            let badge = if *unread > 0 {
                format!(" {}", ui_chat::badge(*unread).as_str())
            } else {
                String::new()
            };
            out.push_str(&format!(
                "<li class=\"chat-dir-row\"><span class=\"chat-nav-hash\">#</span>\
                 <a href=\"/chat/rooms/{slug}\">#{slug}</a>{sub}{badge}</li>\n",
            ));
        }
        out.push_str("</ul>\n");
    }
    out.push_str("</section>\n");
    out
}

/// The create-room form: slug, member checkboxes, Create.
/// Empty for a read-only operator (`fleetd/auth.md`, "Writes").
fn create_room_form(agents: &[String]) -> Html {
    if !limits::writes() {
        return Html::default();
    }
    let mut body = Html::default();
    body.push(&block::h2("Create a room"));
    let mut controls = Html::default();
    controls.push(&Html(String::from("<div class=\"chat-form-row\">")));
    controls.push(&control::labelled("Name", Input::text("slug").size(24).required()));
    controls.push(&Html(String::from("</div>\n<div class=\"chat-member-checks\">")));
    for name in agents {
        controls.push(&control::labelled(name, Input::checkbox("members", name)));
    }
    controls.push(&Html(String::from("</div>\n<div class=\"chat-form-actions\">")));
    controls.push(&Button::new("Create room").strong().submit().html());
    controls.push(&Html(String::from("</div>")));
    body.push(&fields::post(Some("new-room"), Form::Plain, "/chat/rooms", &controls));
    body
}
