//! The agent inbox page's parts beside the transcript (`fleetd/dashboard.md`,
//! "Agent inbox page", artboard `AgentInbox`), each with the id its stream
//! replaces:
//!
//! - `send-hint`: under the send box, when a message sent now arrives
//!   ([`channel::arrival`] for the agent's status), or why the box is
//!   disabled.
//! - `inbox-summary`: the items that wait, those received in the last
//!   24 h by source family and those the wake decision dropped, the last
//!   delivery.
//! - `envelope`: the last envelope delivered, as the context got it, its
//!   entities read back to characters (`<1m ago`, not `&lt;1m ago`).
//! - `items`: one page of the inbox items, newest first, `?before=<id>`
//!   pages back by `dashboard.page_rows`.
//!
//! Every value is the replica's (the `inbox` projection, `inbox_delivered`)
//! but the status, which is supervision's.

use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use daffy_core::control::ErrorBody;
use daffy_core::fleet::dashboard_channel::{self as channel, SendRefusal};
use daffy_core::fleet::supervision::Status;
use daffy_core::inbox::readable;
use daffy_core::replica::read::{self, InboxPage, InboxSummary};
use daffy_core::{Seq, Timestamp};

use super::lists::when_html;
use super::ui::block::{Show, h2, section};
use super::ui::inline::{self, Tone};
use super::ui::kv::{Item, KeyValues};
use super::ui::notice::{Line, Look, phrase};
use super::ui::table::{Row, RowState, Table};
use super::ui::{self, Html, Kind, Value};
use crate::Fleet;
use crate::fleet::error_body;

/// The summary's window.
const DAY: Duration = Duration::from_hours(24);

/// What the parts show of one agent or child.
pub(super) struct Parts {
    pub summary: InboxSummary,
    pub items: InboxPage,
    pub before: Option<Seq>,
    pub now: Timestamp,
}

/// The parts of the replica at `path`; `before` pages the items back.
pub(super) fn read(fleet: &Fleet, path: &Path, before: Option<Seq>) -> Result<Parts, ErrorBody> {
    let now = fleet.clock().now();
    let day = i64::try_from(DAY.as_millis()).unwrap_or(i64::MAX);
    let since = Timestamp(now.as_millis().saturating_sub(day));
    let body = |e: daffy_core::log::LogError| error_body(&e.into());
    let summary = read::inbox_summary(path, since).map_err(body)?;
    let rows = ui::page_rows(fleet.settings());
    let items = read::inbox_page(path, before, rows).map_err(body)?;
    Ok(Parts { summary, items, before, now })
}

/// The note under the send box: why it is `disabled`, else when a message
/// to `agent` in `status` arrives.
pub(super) fn hint(agent: &str, status: &Status, disabled: Option<&SendRefusal>) -> Html {
    if let Some(why) = disabled {
        return refusal(why);
    }
    let line = Line::new().text(&format!(
        "{agent} is {}: {}",
        status.to_string().to_uppercase(),
        channel::arrival(status)
    ));
    phrase(Some("send-hint"), Look::Hint, &line)
}

/// The note of a disabled send box: why, and the fix.
pub(super) fn refusal(why: &SendRefusal) -> Html {
    let line = Line::new().text(&format!("{why}. {}", why.hint()));
    phrase(Some("send-hint"), Look::Warn, &line)
}

fn items_n(n: u64) -> String {
    if n == 1 { "1 item".to_owned() } else { format!("{n} items") }
}

/// The summary and the last envelope; its links under
/// `href` (the agent's or the child's pages).
pub(super) fn side(href: &str, p: &Parts) -> Html {
    let s = &p.summary;
    let mut waiting = items_n(s.waiting);
    if s.deferred > 0 {
        let _ = write!(waiting, " ({} deferred)", s.deferred);
    }
    let families = (!s.families.is_empty()).then(|| {
        let all: Vec<String> = s.families.iter().map(|(f, n)| format!("{f} {n}")).collect();
        all.join(", ")
    });
    let last = s.last.as_ref().map(|d| {
        let seq = d.seq.to_string();
        when_html(d.ts, p.now)
            .then(&Html::text(", seq "))
            .then(&inline::link(&format!("{href}/events/{seq}"), &seq))
    });
    let envelope = s.last.as_ref().map_or_else(
        || ui::empty(Some("envelope"), "No envelope delivered yet."),
        |d| section(Some("envelope"), Show::All, &ui::text::code_preview(&readable(&d.text))),
    );
    let summary = KeyValues::new(Some("inbox-summary")).items([
        Item::new("Pending", Kind::Status, waiting),
        Item::new("Received, 24 h", Kind::Status, items_n(s.received)),
        Item::new("By source, 24 h", Kind::Prose, families),
        Item::new("Dropped (wake), 24 h", Kind::Status, items_n(s.dropped)),
        Item::new("Last delivery", Kind::Status, last),
    ]);
    h2("Inbox summary").then(&summary.render()).then(&h2("Last envelope delivered")).then(&envelope)
}

/// The inbox items table, newest first, its event links under `href`, and
/// the pager to newer and older pages: `page(before)` is the page's link
/// with that items page (it keeps the page's other keys). A pending row is
/// yellow; a body keeps its line breaks and is clamped. On a phone: Id,
/// State and Body.
pub(super) fn items(href: &str, p: &Parts, page_at: &dyn Fn(Option<Seq>) -> String) -> String {
    let page = &p.items;
    if page.items.is_empty() {
        let none = if p.before.is_some() { "No older items." } else { "No items yet." };
        return section(Some("items"), Show::All, &ui::empty(None, none)).into_string();
    }
    let rows = page.items.iter().map(|r| {
        let (row, tone) = match r.status.as_str() {
            "pending" => (Some(RowState::Warn), Some(Tone::Amber)),
            "deferred" => (None, Some(Tone::Amber)),
            "dropped" => (None, Some(Tone::Gray)),
            _ => (None, None),
        };
        let state = tone
            .map_or_else(|| Value::from(r.status.as_str()), |t| inline::tone(&r.status, t).into());
        Row::new()
            .id(format!("item-{}", r.seq))
            .state(row)
            .cell(inline::link(&format!("{href}/events/{}", r.seq), &r.seq.to_string()))
            .cell(when_html(r.ts, p.now))
            .cell(r.item.source.as_str())
            .cell(r.item.sender.as_deref())
            .cell(state)
            .cell(r.item.body.as_str())
    });
    let table = Table::new(None)
        .stack()
        .col("Id", Kind::Ident)
        .wide_col("Received", Kind::Time)
        .wide_col("Source", Kind::Ident)
        .wide_col("From", Kind::Ident)
        .col("State", Kind::Status)
        .col("Body", Kind::Prose)
        .rows(rows)
        .render();
    let newer = p.before.is_some().then(|| page_at(None));
    let older = page.items.last().filter(|_| page.older).map(|oldest| page_at(Some(oldest.seq)));
    let total = usize::try_from(page.total).unwrap_or(usize::MAX);
    let pager = ui::pager(page.items.len(), total, "items", newer.as_deref(), older.as_deref());
    section(Some("items"), Show::All, &table.then(&pager)).into_string()
}
