//! Chat's data as the `ui::chat` components draw it (`fleetd/chat.md`,
//! "`/chat/*` pages"): a message with its sender, its time, its body and
//! attachments (or its redaction), its thread link and its redaction
//! form.

use daffy_core::fleet::AgentName;
use daffy_core::fleet::chat::{
    AttachmentMeta, BlobDisplay, Message, Sender, StoredBody, blob_display,
};
use daffy_core::timefmt::{self, Zone};

use crate::features::chat::api;
use crate::features::dashboard::ui::chat::{
    Attachment, BodyView, LinkView, MessageView, RedactView, Redacted,
};
use crate::features::dashboard::ui::size;

/// The sender's name as a message shows it: the operator, the agent's
/// name, or the external app's id (O15).
pub(super) fn sender(sender: &Sender) -> String {
    match sender {
        Sender::Operator(_) => "operator".to_owned(),
        Sender::Agent(agent) => agent.as_str().to_owned(),
        Sender::External(id) => id.clone(),
    }
}

/// Visual role tag for a message sender (`"operator"`, `"agent"`, `"external"`).
pub(super) fn role(sender: &Sender) -> &'static str {
    match sender {
        Sender::Operator(_) => "operator",
        Sender::Agent(_) => "agent",
        Sender::External(_) => "external",
    }
}

/// The reminder a redaction of `m` gives: the agents that received it are
/// `agents` but the message's own sender (`fleetd/chat.md`, O16).
pub(super) fn reminder_for(m: &Message, agents: &[AgentName]) -> String {
    let receivers: Vec<AgentName> = agents
        .iter()
        .filter(|agent| !matches!(&m.sender, Sender::Agent(own) if own == *agent))
        .cloned()
        .collect();
    api::reminder(m.id, &receivers)
}

/// `m` as the page draws it, with `metas` its attachments, `thread` the
/// link to its thread (a room's top-level message), `back` the page the
/// redaction form returns to and `reminder` its redaction's reminder.
pub(super) fn message(
    m: &Message,
    metas: &[AttachmentMeta],
    thread: Option<LinkView>,
    back: &str,
    reminder: &str,
) -> MessageView {
    let zone = Zone::utc();
    let day = timefmt::weekday(m.created_at, &zone);
    let clock = timefmt::clock(m.created_at, &zone);
    let short_time = format!("{day} {clock}");
    let full_time = timefmt::absolute(m.created_at, &zone);
    let body = match &m.body {
        StoredBody::Live(body) => BodyView::Live {
            text: body.text.clone(),
            attachments: metas.iter().map(attachment).collect(),
        },
        StoredBody::Redacted { by, at } => {
            BodyView::Redacted(Redacted { by: by.clone(), at: timefmt::absolute(*at, &zone) })
        }
    };
    let (redact, purge) = if let StoredBody::Live(_) = &m.body {
        (
            Some(RedactView {
                action: format!("/chat/messages/{}/redact", m.id),
                back: back.to_owned(),
                reminder: reminder.to_owned(),
            }),
            None,
        )
    } else {
        (None, Some(reminder.to_owned()))
    };
    MessageView {
        id: m.id.0,
        sender: sender(&m.sender),
        role: role(&m.sender),
        short_time,
        full_time,
        body,
        thread,
        redact,
        purge,
        is_root: false,
    }
}

/// One attachment: an inline image only for the four image types
/// `blob_display` names, every other type a download link.
fn attachment(meta: &AttachmentMeta) -> Attachment {
    let inline = blob_display(&meta.mime) == BlobDisplay::InlineImage;
    Attachment {
        hash: meta.hash.as_str().to_owned(),
        name: meta.name.clone(),
        inline,
        size: size(usize::try_from(meta.bytes).unwrap_or(usize::MAX)),
    }
}
