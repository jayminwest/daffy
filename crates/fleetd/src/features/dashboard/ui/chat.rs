//! Chat's components (`fleetd/chat.md`, "`/chat/*` pages"; `daffy-7aad04`):
//! a message with monogram avatar, role badge, Markdown prose, attachment
//! cards and discreet actions; the scrollable feed; the elevated bottom
//! composer; and the read marker. Every text goes through a builder or
//! [`escape`]; a message body is safe Markdown ([`markdown`]); an inline image
//! only for the four image types `blob_display` names, every other attachment
//! a download card.

use std::fmt::Write as _;

use super::Html;
use super::control::Input;
use super::markdown;
use super::notice::{self, Line, Look};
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
    /// `"operator"`, `"agent"`, or `"external"` (used for visual styling).
    pub role: &'static str,
    pub short_time: String,
    pub full_time: String,
    pub body: BodyView,
    pub thread: Option<LinkView>,
    pub redact: Option<RedactView>,
    pub purge: Option<String>,
    /// True for the anchor root message of a thread view.
    pub is_root: bool,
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
    pub placeholder: String,
}

/// Deterministic muted color bucket (`0..6`) for a sender monogram.
pub(in crate::features::dashboard) fn sender_hue(name: &str) -> u8 {
    let sum = name.bytes().fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(u32::from(b)));
    u8::try_from(sum % 6).unwrap_or(0)
}

/// Two-letter monogram derived from an agent, room, or operator name.
pub(in crate::features::dashboard) fn initials(name: &str) -> String {
    let cleaned = name.strip_prefix("daffy-").unwrap_or(name);
    let parts: Vec<&str> = cleaned.split(['-', '_', ' ', '.']).filter(|p| !p.is_empty()).collect();
    if parts.len() >= 2 {
        let a = parts[0].chars().next().unwrap_or('?');
        let b = parts[1].chars().next().unwrap_or('?');
        return format!("{a}{b}").to_ascii_uppercase();
    }
    let two: String = cleaned.chars().take(2).collect();
    if two.is_empty() { "?".to_owned() } else { two.to_ascii_uppercase() }
}

/// One row in the `/chat/*` workspace navigation sidebar (`daffy-7aad04`).
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) struct NavItem {
    pub href: String,
    pub label: String,
    /// Optional two-letter monogram (`Some` for DMs; `None` renders `#`).
    pub initials: Option<String>,
    pub hue: u8,
    pub active: bool,
    pub unread: u64,
    pub title: Option<String>,
}

/// Wraps `inner` in `<div class="{class}">...</div>\n`.
pub(in crate::features::dashboard) fn wrap(class: &str, inner: &Html) -> Html {
    Html(format!("<div class=\"{}\">{}</div>\n", escape(class), inner.as_str()))
}

/// Renders the desktop `<aside class="chat-nav">` and compact mobile
/// `<details class="chat-switcher">` wrapping the same navigation rows.
pub(in crate::features::dashboard) fn nav_shell(
    active_label: &str,
    dms: &[NavItem],
    rooms: &[NavItem],
) -> Html {
    let mut rows = String::new();
    write_nav_section(&mut rows, "Direct messages", "No agents", dms);
    write_nav_section(&mut rows, "Rooms", "No rooms yet", rooms);
    Html(format!(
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
    ))
}

fn write_nav_section(out: &mut String, title: &str, empty: &str, items: &[NavItem]) {
    let _ = write!(
        out,
        "<div class=\"chat-nav-sec\">\n<div class=\"chat-nav-title\">{}</div>\n\
         <ul class=\"chat-nav-list\">\n",
        escape(title),
    );
    if items.is_empty() {
        let _ = writeln!(out, "<li class=\"chat-nav-empty\">{}</li>", escape(empty));
    } else {
        for item in items {
            let cls = match (item.active, item.unread > 0) {
                (true, true) => "chat-nav-item active unread",
                (true, false) => "chat-nav-item active",
                (false, true) => "chat-nav-item unread",
                (false, false) => "chat-nav-item",
            };
            let aria = if item.active { " aria-current=\"page\"" } else { "" };
            let tip = item
                .title
                .as_deref()
                .map_or_else(String::new, |t| format!(" title=\"{}\"", escape(t)));
            let icon = item.initials.as_deref().map_or_else(
                || String::from("<span class=\"chat-nav-hash\">#</span>"),
                |av| {
                    format!(
                        "<span class=\"chat-nav-av\" data-hue=\"{}\">{}</span>",
                        item.hue,
                        escape(av),
                    )
                },
            );
            let count = if item.unread > 0 {
                format!(" {}", badge(item.unread).as_str())
            } else {
                String::new()
            };
            let _ = writeln!(
                out,
                "<li class=\"{cls}\"{aria}{tip}>{icon}<a href=\"{}\">{}</a>{count}</li>",
                escape(&item.href),
                escape(&item.label),
            );
        }
    }
    out.push_str("</ul>\n</div>\n");
}

/// A count badge: `n`, for a conversation's unread messages.
pub(in crate::features::dashboard) fn badge(n: u64) -> Html {
    Html(format!("<span class=\"count\">{n}</span>"))
}

/// The feed `id="messages"`, `after` its newest message id (0 when none),
/// holding `items`: one message each, oldest first.
pub(in crate::features::dashboard) fn feed(after: i64, empty_hint: &str, items: &[Html]) -> Html {
    let mut out = format!("<div id=\"messages\" class=\"chat-feed\" data-after=\"{after}\">\n");
    if items.is_empty() {
        let _ = writeln!(
            out,
            "<div id=\"messages-empty\" class=\"chat-empty\">\
             <p class=\"chat-empty-title\">No messages yet.</p>\
             <p class=\"chat-empty-hint\">{}</p></div>",
            escape(empty_hint),
        );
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

/// The elevated bottom composer: hidden `msg_id`, auto-growing textarea,
/// attachment chip tray, accessible Attach label, keyboard hint and Send.
/// Absent for a read-only operator (`fleetd/auth.md`, "Writes").
pub(in crate::features::dashboard) fn composer(c: &ComposerView) -> Html {
    if !super::limits::writes() {
        return Html::default();
    }
    let action = escape(&c.action);
    let blob = escape(&c.blob);
    let hidden = Input::hidden("msg_id", &c.msg_id).html();
    let hidden_hash = |h: &String| Input::hidden("blob", h).html().then(&Html::text("\n"));
    let hashes: Html = c.hashes.iter().map(hidden_hash).collect();
    let area = super::control::message("msg", "text", 4, &c.text, false);
    let placeholder = escape(&c.placeholder);
    Html(format!(
        "<div class=\"chat-composer-wrap\">\n\
         <form id=\"composer\" method=\"post\" action=\"{action}\" \
          enctype=\"multipart/form-data\" data-chat-composer data-blob=\"{blob}\" class=\"chat-composer\">\n\
         {hidden}\n{hashes}\
         <div class=\"chat-composer-input\" data-placeholder=\"{placeholder}\">{area}</div>\n\
         <div id=\"composer-files\" class=\"chat-composer-files\"></div>\n\
         <div class=\"chat-composer-bar\">\n\
           <div class=\"chat-composer-left\">\n\
             <label class=\"chat-attach-btn\">\
               <input type=\"file\" name=\"file\" multiple aria-label=\"Attach files\">\
               <span>Attach</span>\
             </label>\n\
             <span class=\"chat-composer-hint\">&#8984;/Ctrl+Enter to send &middot; paste images</span>\n\
           </div>\n\
           <button type=\"submit\" class=\"chat-send-btn\">Send</button>\n\
         </div>\n\
         </form>\n</div>\n"
    ))
}

/// One message: avatar, sender name and role pill, timestamp, hover-revealed
/// actions (`Reply` / `Redact…`), safe Markdown body, and attachment cards.
pub(in crate::features::dashboard) fn message(m: &MessageView) -> Html {
    let mut out = String::new();
    let hue = sender_hue(&m.sender);
    let av = initials(&m.sender);
    let cls = if m.is_root { "chat-msg is-root" } else { "chat-msg" };
    let role_tag = match m.role {
        "operator" => "<span class=\"chat-role-tag op\">you</span>",
        "external" => "<span class=\"chat-role-tag ext\">app</span>",
        _ => "",
    };
    let _ = write!(
        out,
        "<div id=\"msg-{}\" class=\"{cls}\" data-role=\"{}\">\n\
         <div class=\"chat-avatar\" data-hue=\"{hue}\" aria-hidden=\"true\">{}</div>\n\
         <div class=\"chat-msg-col\">\n\
         <div class=\"chat-msg-head\">\
           <span class=\"chat-sender\">{}</span>{role_tag}\
           <span class=\"time chat-time\" title=\"{}\">{}</span>\
           <span class=\"chat-msg-actions\">",
        m.id,
        m.role,
        escape(&av),
        escape(&m.sender),
        escape(&m.full_time),
        escape(&m.short_time),
    );
    if let Some(t) = &m.thread {
        let _ = write!(
            out,
            "<span class=\"chat-thread-link\"><a href=\"{}\">{}</a></span>",
            escape(&t.href),
            escape(&t.label),
        );
    }
    if super::limits::writes()
        && let Some(r) = &m.redact
    {
        let note = notice::para(None, Look::Hint, &Line::new().text(&r.reminder));
        let action = escape(&r.action);
        let back = escape(&r.back);
        let _ = write!(
            out,
            "<details class=\"chat-redact\"><summary>Redact…</summary>\n\
             <div class=\"chat-redact-pop\">{note}\
             <form id=\"redact-{}\" class=\"action\" method=\"post\" action=\"{action}\">\
             <input type=\"hidden\" name=\"back\" value=\"{back}\">\
             <button type=\"submit\" class=\"danger\">Redact message</button>\
             </form></div></details>",
            m.id,
        );
    }
    out.push_str("</span></div>\n<div class=\"chat-body\">\n");
    write_body(&mut out, m);
    out.push_str("</div>\n</div>\n</div>\n");
    if m.is_root {
        out.push_str("<div class=\"chat-thread-divider\"><span>Replies</span></div>\n");
    }
    Html(out)
}

fn write_body(out: &mut String, m: &MessageView) {
    match &m.body {
        BodyView::Live { text, attachments } => {
            out.push_str(markdown::render(text).as_str());
            write_attachments(out, attachments);
        }
        BodyView::Redacted(r) => {
            let _ = writeln!(
                out,
                "<p class=\"chat-redacted\">redacted by {} at {}</p>",
                escape(&r.by),
                escape(&r.at),
            );
            if let Some(p) = &m.purge {
                let _ = writeln!(out, "<p class=\"chat-purge-note\">{}</p>", escape(p));
            }
        }
    }
}

fn write_attachments(out: &mut String, attachments: &[Attachment]) {
    if attachments.is_empty() {
        return;
    }
    out.push_str("<div class=\"chat-attachments\">");
    for a in attachments {
        if a.inline {
            let _ = write!(
                out,
                "<figure class=\"chat-att-img\"><img src=\"/chat/blobs/{}\" alt=\"{}\"></figure>",
                escape(&a.hash),
                escape(&a.name),
            );
        } else {
            let _ = write!(
                out,
                "<div class=\"chat-att-file\"><a href=\"/chat/blobs/{}\">{}</a> \
                 <span class=\"chat-att-size\">{}</span></div>",
                escape(&a.hash),
                escape(&a.name),
                escape(&a.size),
            );
        }
    }
    out.push_str("</div>\n");
}
