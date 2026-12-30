//! Chat's components (`fleetd/chat.md`, "`/chat/*` pages"): a message, the
//! feed it goes in, the composer and the read marker. Every text goes
//! through a builder or [`escape`]; a message body is safe Markdown
//! ([`markdown`]); an inline image only for the four image types
//! `blob_display` names, every other attachment a download link.

use std::fmt::Write as _;

use super::control::{Button, Input};
use super::fields::{self, Form};
use super::markdown;
use super::notice::{self, Line, Look};
use super::Html;
use crate::html::escape;

/// One attachment of a message, as the page draws it.
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) struct Attachment {
    pub hash: String,
    pub name: String,
    /// `true`: `<img>` (png, jpeg, gif, webp); `false`: a download link.
    pub inline: bool,
    pub size: String,
}

/// A link with its text: a thread, a room.
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) struct LinkView {
    pub href: String,
    pub label: String,
}

/// A redacted body's `redacted by <operator> at <time>`.
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) struct Redacted {
    pub by: String,
    pub at: String,
}

/// A message's body: live text and attachments, or the redaction line.
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) enum BodyView {
    Live { text: String, attachments: Vec<Attachment> },
    Redacted(Redacted),
}

/// The confirmation form of a redaction, with its `daffy purge` reminder.
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) struct RedactView {
    pub action: String,
    pub back: String,
    pub reminder: String,
}

/// One message of a feed.
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) struct MessageView {
    pub id: i64,
    pub sender: String,
    pub short_time: String,
    pub full_time: String,
    pub body: BodyView,
    pub thread: Option<LinkView>,
    pub redact: Option<RedactView>,
    pub purge: Option<String>,
}

/// The composer's form: where it posts, where a pasted image uploads, the
/// hidden `msg_id` (O22), the kept text and uploaded blob hashes of a
/// refused post.
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) struct ComposerView {
    pub action: String,
    pub blob: String,
    pub msg_id: String,
    pub text: String,
    pub hashes: Vec<String>,
}

/// A count badge: `n`, for a conversation's unread messages.
pub(in crate::features::dashboard) fn badge(n: u64) -> Html {
    Html(format!("<span class=\"count\">{n}</span>"))
}

/// The feed `id="messages"`, `after` its newest message id (0 when none),
/// holding `items`: one message each, oldest first.
pub(in crate::features::dashboard) fn feed(after: i64, items: &[Html]) -> Html {
    let mut out = format!("<div id=\"messages\" data-after=\"{after}\">\n");
    if items.is_empty() {
        out.push_str("<p id=\"messages-empty\" class=\"gray\">No messages yet.</p>\n");
    }
    for item in items {
        out.push_str(item.as_str());
    }
    out.push_str("</div>\n");
    Html(out)
}

/// The marker `dash.js` reads to advance the operator's cursor with
/// `POST <read_url>` (a `GET` changes nothing, invariant 11).
pub(in crate::features::dashboard) fn read_marker(read_url: &str, through: i64) -> Html {
    Html(format!(
        "<span id=\"chat-read\" data-read=\"{}\" data-through=\"{through}\" hidden></span>\n",
        escape(read_url)
    ))
}

/// The composer: hidden `msg_id`, textarea, optional file input and Send.
/// Absent for a read-only operator (`fleetd/auth.md`, "Writes").
pub(in crate::features::dashboard) fn composer(c: &ComposerView) -> Html {
    if !super::limits::writes() {
        return Html::default();
    }
    let action = escape(&c.action);
    let blob = escape(&c.blob);
    let hint = fields::hint_label(
        "msg",
        &Line::new().text("Cmd/Ctrl+Enter sends. Paste an image or choose a file to attach."),
    );
    let hidden = Input::hidden("msg_id", &c.msg_id).html();
    let hashes: Html = c
        .hashes
        .iter()
        .map(|h| Input::hidden("blob", h).html().then(&Html::text("\n")))
        .collect();
    let area = super::control::message("msg", "text", 4, &c.text, false);
    let file = Html(String::from(
        "<input type=\"file\" name=\"file\" multiple aria-label=\"Attach files\">",
    ));
    let send = Button::new("Send").strong().submit().html();
    let bar = fields::bar(None, &file.then(&send));
    let attached = Html(String::from("<div id=\"composer-files\" class=\"bar\"></div>"));
    let body: Html = [
        hidden,
        Html::text("\n"),
        hashes,
        area,
        Html::text("\n"),
        attached,
        Html::text("\n"),
        bar,
    ]
    .into_iter()
    .collect();
    Html(format!(
        "<form id=\"composer\" method=\"post\" action=\"{action}\" enctype=\"multipart/form-data\" \
         data-chat-composer data-blob=\"{blob}\">\n{hint}\n{body}</form>\n"
    ))
}

/// One message: its sender and time, its body (safe Markdown, or
/// `redacted by … at …` with the reminder), its attachments, its thread
/// link and, for a live message and a writer, the redaction form.
pub(in crate::features::dashboard) fn message(m: &MessageView) -> Html {
    let mut out = String::new();
    let _ = write!(
        out,
        "<div id=\"msg-{}\">\n<div class=\"bar\"><b>{}</b> <span class=\"time gray\"><span \
         title=\"{}\">{}</span></span>",
        m.id,
        escape(&m.sender),
        escape(&m.full_time),
        escape(&m.short_time),
    );
    if let Some(t) = &m.thread {
        let _ = write!(out, " <a href=\"{}\">{}</a>", escape(&t.href), escape(&t.label));
    }
    out.push_str("</div>\n");
    match &m.body {
        BodyView::Live { text, attachments } => {
            out.push_str(markdown::render(text).as_str());
            if !attachments.is_empty() {
                out.push_str("<div class=\"bar\">");
                for a in attachments {
                    if a.inline {
                        let _ = write!(
                            out,
                            "<img src=\"/chat/blobs/{}\" alt=\"{}\">",
                            escape(&a.hash),
                            escape(&a.name)
                        );
                    } else {
                        let _ = write!(
                            out,
                            "<a href=\"/chat/blobs/{}\">{}</a>",
                            escape(&a.hash),
                            escape(&a.name)
                        );
                        let _ = write!(
                            out,
                            " <span class=\"small gray\">{}</span>",
                            escape(&a.size)
                        );
                    }
                }
                out.push_str("</div>\n");
            }
        }
        BodyView::Redacted(r) => {
            let _ = writeln!(
                out,
                "<p class=\"gray\">redacted by {} at {}</p>",
                escape(&r.by),
                escape(&r.at)
            );
            if let Some(p) = &m.purge {
                let _ = writeln!(out, "<p class=\"small amb\">{}</p>", escape(p));
            }
        }
    }
    if super::limits::writes()
        && let Some(r) = &m.redact
    {
        let note = notice::para(None, Look::Hint, &Line::new().text(&r.reminder));
        let controls = Input::hidden("back", &r.back)
            .html()
            .then(&Button::new("Redact message").danger().submit().html());
        let id = format!("redact-{}", m.id);
        let form = fields::post(Some(id.as_str()), Form::Action, &r.action, &controls);
        let _ = write!(
            out,
            "<details class=\"more\"><summary>Redact…</summary>\n{note}{form}</details>\n"
        );
    }
    out.push_str("</div>\n");
    Html(out)
}
