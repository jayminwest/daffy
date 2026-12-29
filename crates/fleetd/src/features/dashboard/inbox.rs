//! The dashboard channel's pages (`fleetd/dashboard.md`, "The dashboard
//! channel"):
//!
//! - `GET /agents/<a>/trigger?before=<id>` (artboard `AgentInbox`; the
//!   Trigger page, M9, was `/inbox`): the "Woke on" box, then the
//!   transcript (the operator's items and the agent's sends to `dashboard`,
//!   from the replica), the send box, the pending timers, the channels,
//!   the inbox summary, the last envelope and the "Definition fields" of
//!   Trigger (`trigger`), in one column; under them the inbox items
//!   (`inbox_parts`). The box has a hidden `msg_id` made at render; it is
//!   disabled, with the fix, while the running definition does not enable
//!   `dashboard`, else its note says when a message arrives.
//! - `POST /agents/<a>/send {msg_id, text}`: queues the message in the
//!   inbound queue and wakes the agent's long-poll, then 303 to the
//!   Trigger page. A refusal is 409: the page with an error box, the text kept.
//!
//! The rules (refusals, the item, the transcript) are
//! `daffy_core::fleet::dashboard_channel`'s.

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::header::LOCATION;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use daffy_core::Seq;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::auth::User;
use daffy_core::fleet::dashboard::charts::Range;
use daffy_core::fleet::dashboard_channel::{
    self as channel, By, Delivery, Post, SendRefusal, Transcript,
};
use daffy_core::fleet::{AgentName, FleetDb, supervision};
use daffy_core::replica::{self, read};
use daffy_core::timefmt::{self, Zone};

use super::agent::known;
use super::heads::{self, Tab};
use super::inbox_parts as parts;
use super::post::Post as Form;
use super::ui::block::{self, Show, h2, section};
use super::ui::control::{self, Button, Input};
use super::ui::fields::{self, Form as FormLook};
use super::ui::inline::{Tone, link, on_phone, titled, tone};
use super::ui::notice::{Line, Look as Shade, para};
use super::ui::table::{Row, RowState, Table};
use super::ui::{self, Html, Kind};
use super::{Dash, agent_href, charts, error_box, not_found, primitives, trigger, views};
use crate::Fleet;
use crate::features::auth::Operator;
use crate::features::dashboard::blocking;
use crate::fleet::error_body;

/// The routes of this module, for the dashboard's router.
pub(super) fn routes() -> Router<Dash> {
    Router::new()
        .route("/agents/{agent}/trigger", get(page))
        .route("/agents/{agent}/send", post(send))
}

/// Where the inbox page is: the page of its items (`?before=<seq>`) and
/// of its messages (`?msg_before=<seq>`), each the newest when `None`,
/// and its charts' range (`?days=`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Paged {
    pub items: Option<Seq>,
    pub messages: Option<Seq>,
    pub range: Range,
}

impl Paged {
    /// The place a page's query names.
    pub fn of(query: &[(String, String)]) -> Self {
        let seq = |key: &str| {
            query.iter().find(|(k, _)| k == key).and_then(|(_, v)| v.parse().ok()).map(Seq)
        };
        Self { items: seq("before"), messages: seq("msg_before"), range: charts::range_of(query) }
    }

    /// The query of the page, for its links back to itself: each pager's
    /// key and the range, each left out at its default.
    pub fn query(&self) -> String {
        let keys = [("before", self.items), ("msg_before", self.messages)];
        let mut set: Vec<String> =
            keys.iter().filter_map(|(k, v)| v.map(|v| format!("{k}={v}"))).collect();
        if self.range != Range::default() {
            set.push(format!("days={}", self.range.query()));
        }
        if set.is_empty() { String::new() } else { format!("?{}", set.join("&")) }
    }

    /// The Trigger page of `agent` at this place.
    fn href(&self, agent: &str) -> String {
        format!("{}/trigger{}", agent_href(agent), self.query())
    }
}

/// The send box as the operator left it: a refused post keeps its text.
#[derive(Default)]
pub(super) struct SendForm {
    msg_id: String,
    text: String,
}

/// The inbox page's `<main>` for `agent` (in `agents`), from `db` (a
/// reader) and its replica, at `at`. `refused` is
/// the error box of a refused post, whose text the box keeps. The stream
/// renders the page with it too.
pub(super) fn main(
    fleet: &Fleet,
    db: &FleetDb,
    name: &AgentName,
    at: Paged,
    refused: Option<(&ErrorBody, &SendForm)>,
) -> Result<String, ErrorBody> {
    let agent = name.as_str();
    let path = replica::file(fleet.data(), agent);
    let sqlite = |e: daffy_core::log::LogError| error_body(&e.into());
    let enabled = channel::enabled(&path).map_err(sqlite)?;
    let disabled = (!enabled).then(|| SendRefusal::NotEnabled { agent: agent.to_owned() });
    let rows = ui::page_rows(fleet.settings());
    let messages = channel::transcript(&path, at.messages, rows).map_err(sqlite)?;
    let parts = parts::read(fleet, &path, at.items)?;
    let status = crate::features::supervision::view(fleet, db, name).status;
    let own = trigger::read(fleet, db, &primitives::subject(name))?;
    let mut main =
        heads::agent_head(agent, &views::agent_head(fleet, name)?, &status, Tab::Trigger);
    if let Some((e, _)) = refused {
        main.push_str(&error_box(e));
    }
    main.push_str(&own.woke);
    let s = primitives::subject(name);
    if let Some(o) = primitives::open(fleet, s.clone())? {
        let replica = o.store.db();
        main.push_str(&charts::primitive(fleet, db, &s, replica, (Tab::Trigger, at.range), |r| {
            charts::trigger::rows(replica, r)
        })?);
    }
    let only = Line::new()
        .text("Only items with source ")
        .code("dashboard")
        .text(" and the agent's ")
        .code("send")
        .text(" to ")
        .code("dashboard")
        .text(". Slack and agent traffic is in the inbox items below.");
    let mut left = h2("Messages from this dashboard").then(&para(None, Shade::Hint, &only));
    left.push(&transcript(agent, &messages, at));
    let kept = refused.map(|(_, f)| f);
    let note = parts::hint(agent, &status, disabled.as_ref());
    let send = send_box(agent, disabled.is_some(), &note, kept, &Look::Inbox);
    // A box that cannot send is one line until asked for; open when it
    // keeps a refused post's text. A read-only operator has no box, and no
    // line for one (`fleetd/auth.md`, "Writes").
    if !send.is_empty() {
        left.push(&match &disabled {
            Some(why) => {
                block::folded(&format!("Send a message to {agent}: {why}"), kept.is_some(), &send)
            }
            None => send,
        });
    }
    let timers = read::timers(&path).map_err(sqlite)?;
    left.push(&trigger::timers(&agent_href(agent), &timers, fleet.clock().now()));
    left.push(&own.channels);
    // One column: the last envelope can be longer than a screen, so it is
    // no side pane's (`fleetd/dashboard-design.md`, "Layouts").
    left.push(&parts::side(&agent_href(agent), &parts));
    left.push(&own.fields);
    main.push_str(left.as_str());
    main.push_str(block::h2("Inbox items").as_str());
    let items_at = |items| Paged { items, ..at }.href(agent);
    main.push_str(&parts::items(&agent_href(agent), &parts, &items_at));
    Ok(main)
}

impl Dash {
    /// The inbox page of `agent` at `at` with `status`; `refused` is the error box of a refused post, whose text the box
    /// keeps.
    async fn inbox_page(
        &self,
        (user, headers, uri): (&User, &HeaderMap, &Uri),
        agent: &str,
        at: Paged,
        status: StatusCode,
        refused: Option<(ErrorBody, SendForm)>,
    ) -> Response {
        // After a refused post too: the theme link goes back to the page.
        let path = format!("{}{}", heads::href(agent, Tab::Trigger), at.query());
        let read = known(&self.fleet, agent.to_owned(), move |fleet, db, name| {
            main(fleet, db, name, at, refused.as_ref().map(|(e, f)| (e, f)))
        });
        match read.await {
            Ok(Some(main)) => {
                self.page(user, headers, &path, status, &format!("{agent}: trigger"), &main).await
            }
            Ok(None) => not_found(&self.fleet, user, headers, uri).await,
            Err(e) => self.failed(user, headers, &path, &e).await,
        }
    }
}

/// One page of the messages, oldest first, as a data table (artboard
/// `AgentInbox`): Time, From, Message and Seq, which opens the event, then
/// the pager (`?msg_before=<seq>`, the page `at` is; its links keep the
/// items' page and the range). A message keeps
/// its line breaks and is clamped; a reply being sent says so, one that
/// failed to send is a red row with the error. On a phone, where only the
/// Message shows, its first line is who wrote it and when.
pub(super) fn transcript(agent: &str, page: &Transcript, at: Paged) -> Html {
    let href = agent_href(agent);
    let rows = page.messages.iter().map(|m| {
        let (who, state, note) = match &m.by {
            By::Operator { sender } => (sender.as_str(), None, None),
            By::Agent(Delivery::Sent) => (agent, None, None),
            By::Agent(Delivery::Sending) => (agent, None, Some(tone("sending", Tone::Gray))),
            By::Agent(Delivery::Failed { error }) => {
                (agent, Some(RowState::Bad), Some(tone(&format!("not sent: {error}"), Tone::Red)))
            }
        };
        let zone = Zone::utc();
        let at = format!("{} {}", timefmt::weekday(m.at, &zone), timefmt::clock(m.at, &zone));
        let mut text = on_phone(&format!("{who}, {at}")).then(&Kind::Prose.cell(&m.text));
        if let Some(note) = note {
            text = text.then(&Html::text("\n")).then(&note);
        }
        let seq = m.seq.get();
        Row::new()
            .id(format!("msg-{seq}"))
            .state(state)
            .cell(titled(&at, &timefmt::absolute(m.at, &zone)))
            .cell(who)
            .cell(text)
            .cell(link(&format!("{href}/events/{seq}"), &seq.to_string()))
    });
    let table = Table::new(None)
        .wide_col("Time", Kind::Time)
        .wide_col("From", Kind::Ident)
        .col("Message", Kind::Prose)
        .wide_col("Seq", Kind::Ident)
        .empty(if page.total == 0 { "No messages yet." } else { "No older messages." })
        .rows(rows)
        .render();
    let newer = at.messages.is_some().then(|| Paged { messages: None, ..at }.href(agent));
    let older = page.messages.first().filter(|_| page.older);
    let older = older.map(|m| Paged { messages: Some(m.seq), ..at }.href(agent));
    let pager = if page.total == 0 {
        Html::default()
    } else {
        ui::pager(page.messages.len(), page.total, "messages", newer.as_deref(), older.as_deref())
    };
    section(Some("transcript"), Show::All, &table.then(&pager))
}

/// Where a send box is: the inbox page's, or the phone's on the agent page
/// (artboard `PhoneAgent`: `Message <a>`, shown below 700 px only).
enum Look {
    Inbox,
    Phone,
}

/// The phone's send box on the Overview of `agent`; `disabled` with the
/// fix while the dashboard is not enabled. A send goes to the Trigger page.
pub(super) fn phone_send_box(agent: &str, disabled: Option<&SendRefusal>) -> Html {
    let note = disabled.map(parts::refusal).unwrap_or_default();
    send_box(agent, disabled.is_some(), &note, None, &Look::Phone)
}

/// The send box, a fieldset with where the message goes: a new `msg_id`,
/// or the refused form's, and `note` (HTML) beside the button. `disabled`
/// while the dashboard is not enabled. A read-only operator has no send box
/// (`fleetd/auth.md`, "Writes").
fn send_box(
    agent: &str,
    disabled: bool,
    note: &Html,
    kept: Option<&SendForm>,
    look: &Look,
) -> Html {
    if !ui::limits::writes() {
        return Html::default();
    }
    let msg_id = kept
        .map(|f| f.msg_id.as_str())
        .filter(|id| channel::valid_msg_id(id))
        .map_or_else(|| uuid::Uuid::new_v4().simple().to_string(), str::to_owned);
    let (form, legend, label, rows) = match look {
        Look::Inbox => (
            FormLook::Plain,
            format!("Send a message to {agent}"),
            Line::new()
                .text(&format!("Arrives in {agent}'s inbox with source "))
                .code("dashboard")
                .text(", from you. The agent replies with ")
                .code("send")
                .text(" to ")
                .code("dashboard")
                .text("."),
            4,
        ),
        Look::Phone => (
            FormLook::Narrow,
            format!("Message {agent}"),
            Line::new().text("Source ").code("dashboard").text("."),
            2,
        ),
    };
    let nl = Html::text("\n");
    let text = kept.map_or("", |f| f.text.as_str());
    let send = Button::new("Send").disabled(disabled).html().then(note);
    let body: Html = [
        nl.clone(),
        fields::hint_label("msg", &label),
        nl.clone(),
        Input::hidden("msg_id", msg_id).html(),
        nl.clone(),
        control::message("msg", "text", rows, text, disabled),
        nl.clone(),
        fields::bar(None, &send),
        nl.clone(),
    ]
    .into_iter()
    .collect();
    let set = fields::fieldset(None, &legend, &body).trim_end();
    let action = format!("{}/send", agent_href(agent));
    fields::post(Some("send"), form, &action, &set).then(&nl)
}

/// `GET /agents/<a>/trigger?before=<id>`.
async fn page(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(agent): Path<String>,
    Query(q): Query<Vec<(String, String)>>,
) -> Response {
    d.inbox_page((&user, &headers, &uri), &agent, Paged::of(&q), StatusCode::OK, None).await
}

/// `POST /agents/<a>/send`.
async fn send(State(d): State<Dash>, Path(agent): Path<String>, f: Form) -> Response {
    let form = SendForm { msg_id: f.raw("msg_id").to_owned(), text: f.raw("text").to_owned() };
    let Form { user, headers, uri, .. } = f;
    let fleet = d.fleet.clone();
    let (name, who) = (agent.clone(), user.clone());
    let (msg_id, text) = (form.msg_id.clone(), form.text.clone());
    let sent = blocking(move || {
        let known = fleet.reader().and_then(|db| supervision::agents(db.db()));
        if !known.map_err(|e| error_body(&e))?.contains(&name) {
            return Ok(None);
        }
        let path = replica::file(fleet.data(), &name);
        let max = fleet.settings().max_text.0;
        let now = fleet.clock().now();
        let post = Post { agent: &name, user: &who, msg_id: &msg_id, text: &text };
        let sent = fleet.write(|db| channel::send(db.db(), &path, &post, max, now));
        sent.map(Some).map_err(|e| error_body(&e))
    })
    .await;
    let inbox = heads::href(&agent, Tab::Trigger);
    match sent {
        Ok(Some(Ok(_))) => {
            crate::features::inbound::wake(&d.fleet);
            let to =
                HeaderValue::from_str(&inbox).unwrap_or_else(|_| HeaderValue::from_static("/"));
            (StatusCode::SEE_OTHER, [(LOCATION, to)]).into_response()
        }
        Ok(Some(Err(refusal))) => {
            let e = ErrorBody::new(
                refusal.code(),
                refusal.to_string(),
                Some(refusal.hint().to_owned()),
            );
            let status = StatusCode::CONFLICT;
            let at = Paged::default();
            d.inbox_page((&user, &headers, &uri), &agent, at, status, Some((e, form))).await
        }
        Ok(None) => not_found(&d.fleet, &user, &headers, &uri).await,
        Err(e) => d.failed(&user, &headers, &inbox, &e).await,
    }
}

#[cfg(test)]
mod tests {
    use daffy_core::fleet::dashboard_channel::Message;
    use daffy_core::{Seq, Timestamp};

    use super::*;

    fn message(seq: u64, by: By, text: &str) -> Message {
        // Tue 27 Oct 2026 17:41 UTC.
        Message { seq: Seq(seq), at: Timestamp(1_793_122_860_000), by, text: text.into() }
    }

    /// The transcript's markup as text.
    fn transcript(agent: &str, page: &Transcript, at: Paged) -> String {
        super::transcript(agent, page, at).into_string()
    }

    fn page(messages: Vec<Message>) -> Transcript {
        Transcript { total: messages.len(), messages, older: false }
    }

    #[test]
    fn the_transcript_is_a_table_whose_messages_keep_their_line_breaks_and_a_failed_send_is_red() {
        let messages = vec![
            message(4, By::Operator { sender: "op@x.y".into() }, "a\nb <c>"),
            message(7, By::Agent(Delivery::Sending), "on it"),
            message(9, By::Agent(Delivery::Failed { error: "down <x>".into() }), "done"),
        ];
        let t = transcript("pm", &page(messages), Paged::default());
        assert!(
            t.starts_with("<div id=\"transcript\">\n<div class=\"tbox\"><table class=\"g full\">"),
            "{t}"
        );
        // On a phone the Message alone shows: who wrote it and when lead it.
        let phone_4 = "<span class=\"narrow gray\">op@x.y, Tue 17:41</span>";
        assert!(
            t.contains(&format!(
                "<tr id=\"msg-4\"><td class=\"time wide\"><span title=\"2026-10-27 17:41 +00:00\">\
                 Tue 17:41</span></td><td class=\"id wide\">op@x.y</td><td class=\"prose\">{phone_4}a\nb &lt;c&gt;</td>\
                 <td class=\"id wide\"><a href=\"/agents/pm/events/4\">4</a></td></tr>"
            )),
            "{t}"
        );
        assert!(
            t.contains(
                "<td class=\"prose\"><span class=\"narrow gray\">pm, Tue 17:41</span>on it\n\
                 <span class=\"gray\">sending</span></td>"
            ),
            "{t}"
        );
        assert!(t.contains("<tr id=\"msg-9\" class=\"bad\">"), "{t}");
        assert!(
            t.contains("</span>done\n<span class=\"red\">not sent: down &lt;x&gt;</span></td>"),
            "{t}"
        );
        // One page of all: the pager says so, with no link.
        assert!(
            t.ends_with("</table></div>\n<p class=\"pager\">3 of 3 messages.</p>\n</div>\n"),
            "{t}"
        );
        assert_eq!(
            transcript("pm", &Transcript::default(), Paged::default()),
            "<div id=\"transcript\">\n<p class=\"gray\">No messages yet.</p>\n</div>\n"
        );
    }

    #[test]
    fn the_transcript_pages_back_from_its_oldest_message_shown() {
        let by = || By::Operator { sender: "op@x.y".into() };
        let newest = Transcript {
            messages: vec![message(7, by(), "b"), message(9, by(), "c")],
            total: 120,
            older: true,
        };
        let t = transcript("pm", &newest, Paged::default());
        assert!(
            t.contains(
                "<p class=\"pager\">2 of 120 messages. \
                 <a href=\"/agents/pm/trigger?msg_before=7\">older</a></p>"
            ),
            "{t}"
        );
        let last = Transcript { messages: vec![message(4, by(), "a")], total: 120, older: false };
        let t = transcript("pm", &last, Paged { messages: Some(Seq(7)), ..Paged::default() });
        assert!(
            t.contains(
                "<p class=\"pager\">1 of 120 messages. <a href=\"/agents/pm/trigger\">newer</a></p>"
            ),
            "{t}"
        );
        let past = Transcript { messages: Vec::new(), total: 120, older: false };
        assert!(
            transcript("pm", &past, Paged { messages: Some(Seq(1)), ..Paged::default() })
                .contains("No older messages.")
        );
    }

    #[test]
    fn a_page_links_back_to_itself_with_both_of_its_pages_and_its_range() {
        let q = |s: &[(&str, &str)]| -> Vec<(String, String)> {
            s.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
        };
        let at = Paged::of(&q(&[("msg_before", "40"), ("before", "x"), ("days", "7")]));
        assert_eq!((at.items, at.messages), (None, Some(Seq(40))));
        assert_eq!(at.query(), "?msg_before=40&days=7");
        let both = Paged::of(&q(&[("before", "9"), ("msg_before", "40"), ("days", "14")]));
        assert_eq!(both.query(), "?before=9&msg_before=40");
        assert_eq!(
            Paged { items: None, ..at }.href("pm"),
            "/agents/pm/trigger?msg_before=40&days=7"
        );
        assert_eq!(Paged::default().query(), "");
    }

    #[test]
    fn a_long_markdown_message_keeps_its_lines_and_is_clamped_with_its_size() {
        let text = (0..62)
            .map(|i| format!("**{i}. Retire gate** - the step {i} of the plan, with its reasons"))
            .collect::<Vec<_>>()
            .join("\n- ");
        assert!((4000..4200).contains(&text.len()), "{}", text.len());
        let t = transcript(
            "pm",
            &page(vec![message(4, By::Operator { sender: "op@x.y".into() }, &text)]),
            Paged::default(),
        );
        let head: Vec<&str> =
            text.lines().take(ui::limits::Limits::default().cell_lines()).collect();
        let shown = format!("</span>{}<details class=\"more\">", head.join("\n"));
        assert!(t.contains(&shown), "{t}");
        assert!(t.contains("<summary>show all (4.0 KB)</summary>"), "{t}");
    }
}
