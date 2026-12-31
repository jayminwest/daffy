//! The `/chat` directory view (`daffy-7aad04`): DM and room cards inside
//! the workspace shell, plus the create-room form for writers.

use daffy_core::fleet::AgentName;

use super::sidebar::{self, Directory};
use crate::features::dashboard::ui::Html;
use crate::features::dashboard::ui::block;
use crate::features::dashboard::ui::chat::{self as ui_chat, DirDmView, DirRoomView};
use crate::features::dashboard::ui::control::{self, Button, Input};
use crate::features::dashboard::ui::fields::{self, Form};
use crate::features::dashboard::ui::limits;

/// Renders the `/chat` directory `<main>`.
pub(super) fn render(agents: &[String], dir: &Directory) -> String {
    let nav = sidebar::render(dir, "/chat", "All conversations");
    let dms: Vec<DirDmView> = dir
        .dms
        .iter()
        .map(|(a, unread)| DirDmView { slug: a.as_str().to_owned(), unread: *unread })
        .collect();
    let rooms: Vec<DirRoomView> = dir
        .rooms
        .iter()
        .map(|(room, members, unread)| {
            let names: Vec<&str> = members.iter().map(AgentName::as_str).collect();
            DirRoomView {
                slug: room.as_str().to_owned(),
                members: names.join(", "),
                unread: *unread,
            }
        })
        .collect();
    let form = create_room_form(agents);
    ui_chat::directory_page(&nav, &dms, &rooms, &form).into_string()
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
    let name_field = control::labelled("Name", Input::text("slug").size(24).required());
    controls.push(&ui_chat::form_row(&name_field));
    let mut checks = Html::default();
    for name in agents {
        checks.push(&control::labelled(name, Input::checkbox("members", name)));
    }
    controls.push(&ui_chat::member_checks(&checks));
    controls.push(&Button::new("Create room").strong().submit().html());
    body.push(&fields::post(Some("new-room"), Form::Plain, "/chat/rooms", &controls));
    body
}
