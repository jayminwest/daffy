//! The fleet's list pages (`fleetd/dashboard.md`, "Pages"), as grid
//! tables in the look of their artboards ("Look"):
//!
//! - `GET /inbox` (`FleetInbox`): the inbox items that wait, of every
//!   agent, oldest first, under the count and oldest item of each agent.
//! - `GET /alerts` (`Alerts`): the alert and procedure push rows of the
//!   last 24 h and every open alert, newest first, with delivery and ack
//!   (`sup::listing`, as `daffy fleet alerts`); each open one has an Ack
//!   button and a checkbox of the acknowledge form (`forms::ack`); a push
//!   has no ack and links its procedure.
//! - `GET /events?before=<seq>` (`Alerts`, "Fleet events"):
//!   `fleet_events`, newest first, by `dashboard.page_events`, as log lines
//!   (`ui::log`).
//! - `GET /definitions` (`Definition`, "Other agents"): each agent's
//!   running and latest version.
//!
//! Classes: a row `bad` (open alert) or `warn` (pending item, definition
//! not running); the other rows of a `zebra` table alternate; the inbox's
//! cells have their content kind's class.

use std::fmt::Write as _;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::dashboard::charts::Range;
use daffy_core::fleet::supervision::{self as sup, listing};
use daffy_core::fleet::{AgentName, FleetDb, definitions};
use daffy_core::logline;
use daffy_core::replica::{self, read};
use daffy_core::timefmt::{self, Zone};
use daffy_core::{Seq, Timestamp};
use serde::Deserialize;

use super::alerts::{agent_cell, cell_text, code_cell};
use super::charts::{self, Ranged};
use super::ui::block::h2;
use super::ui::inline::{Tone, link};
use super::ui::log::{Line, LogBlock};
use super::ui::notice::{Line as Text, Look, para};
use super::ui::table::{Row, RowState, Table};
use super::ui::{self, Html, Kind, Value};
use super::{Dash, agent_href, forms};
use crate::Fleet;
use crate::features::auth::Operator;
use crate::fleet::error_body;

/// The Alerts page's path: each of its forms' way back.
const BACK: &str = "/alerts";

/// How far back `/alerts` lists acknowledged alerts.
const ALERTS_BACK: Duration = Duration::from_hours(24);

fn time(t: Timestamp) -> String {
    timefmt::absolute(t, &Zone::utc())
}

/// `t` as `MM-DD HH:MM:SS`, the full time (its year) as its title: one
/// form for every time, so a column never mixes a clock with a date.
/// `now` is the caller's clock, kept for the pages that pass it.
pub(super) fn when_html(t: Timestamp, _now: Timestamp) -> ui::Html {
    let full = time(t);
    let short = format!(
        "{} {}",
        timefmt::day(t, &Zone::utc()).get(5..10).unwrap_or_default(),
        timefmt::clock_secs(t, &Zone::utc())
    );
    ui::inline::titled(&short, &full)
}

fn agents(db: &FleetDb) -> Result<Vec<AgentName>, ErrorBody> {
    let names = sup::agents(db.db()).map_err(|e| error_body(&e))?;
    Ok(names.iter().filter_map(|n| AgentName::parse(n).ok()).collect())
}

impl Dash {
    /// `main` of `f` on a reader, in the frame; the 500 page if it fails.
    pub(super) async fn list(
        &self,
        user: &daffy_core::fleet::auth::User,
        headers: &HeaderMap,
        path: &str,
        title: &str,
        f: impl FnOnce(&Fleet, &FleetDb) -> Result<String, ErrorBody> + Send + 'static,
    ) -> Response {
        let fleet = self.fleet.clone();
        let main = crate::features::dashboard::blocking(move || {
            let db = fleet.reader().map_err(|e| error_body(&e))?;
            f(&fleet, &db)
        })
        .await;
        match main {
            Ok(main) => self.page(user, headers, path, StatusCode::OK, title, &main).await,
            Err(e) => self.failed(user, headers, path, &e).await,
        }
    }
}

/// The fleet inbox's `<main>`: every agent's waiting items, oldest first,
/// `dashboard.page_rows` a page from the `skip`th (`?skip=<n>`: the
/// rows come from many replicas, so an offset is the page's key).
pub(super) fn inbox(
    fleet: &Fleet,
    db: &FleetDb,
    range: Range,
    skip: usize,
) -> Result<String, ErrorBody> {
    let limit = fleet.settings().page_events;
    let mut items = Vec::new();
    for agent in agents(db)? {
        let path = replica::file(fleet.data(), agent.as_str());
        let waiting = read::waiting(&path, limit).map_err(|e| {
            ErrorBody::new("replica", format!("cannot read the replica of {agent}: {e}"), None)
        })?;
        items.extend(waiting.into_iter().map(|w| (agent.clone(), w)));
    }
    items.sort_by_key(|(agent, w)| (w.ts, agent.to_string(), w.seq));
    let now = fleet.clock().now();
    let by = by_agent(&items);
    let lead = format!(
        "Every agent's waiting items in one list, oldest first. {} items wait across {} agents.",
        items.len(),
        by.len(),
    );
    let mut main = format!(
        "{}{}",
        ui::block::h1("Inbox, all agents"),
        para(Some("waiting"), Look::Gray, &Text::new().text(&lead))
    );
    main.push_str(&charts::inbox(fleet, db, &Ranged::new(fleet, db, range)?)?);
    let left = waiting(&items, skip, ui::page_rows(fleet.settings()) as usize, now);
    let rows = by.iter().map(|(agent, (n, oldest))| {
        Row::new()
            .cell(link(&format!("{}/trigger", agent_href(agent)), agent))
            .cell(n.to_string())
            .cell(timefmt::span(now.saturating_since(*oldest)))
    });
    let by_agent = Table::new(Some("by-agent"))
        .col("Agent", Kind::Ident)
        .col("Waiting", Kind::Num)
        .col("Oldest", Kind::Time)
        .rows(rows);
    // The summary is short: above the list, not a side pane beside it.
    main.push_str(h2("Waiting by agent").then(&by_agent.render()).as_str());
    main.push_str(h2("Waiting items").then(&left).as_str());
    Ok(main)
}

/// One page of `items` (oldest first) from the `skip`th, `page` rows,
/// and the pager when there is more than one page. On a phone: Agent, Id,
/// State and Body.
fn waiting(
    items: &[(AgentName, read::InboxRow)],
    skip: usize,
    page: usize,
    now: Timestamp,
) -> Html {
    let page = page.max(1);
    let skip = skip.min(items.len().saturating_sub(1) / page * page);
    let shown = &items[skip..items.len().min(skip + page)];
    let rows = shown.iter().map(|(agent, w)| {
        let href = agent_href(agent.as_str());
        let (row, tone) = if w.status == "pending" {
            (Some(RowState::Warn), Tone::Amber)
        } else {
            (None, Tone::Gray)
        };
        Row::new()
            .id(format!("item-{agent}-{}", w.seq))
            .state(row)
            .cell(when_html(w.ts, now))
            .cell(link(&format!("{href}/trigger"), agent.as_str()))
            .cell(link(&format!("{href}/events/{}", w.seq), &w.seq.to_string()))
            .cell(w.item.source.as_str())
            .cell(w.item.sender.as_deref())
            .cell(ui::inline::tone(&w.status, tone))
            .cell(w.item.body.as_str())
    });
    let mut out = Table::new(Some("inbox"))
        .stack()
        .wide_col("Received", Kind::Time)
        .col("Agent", Kind::Ident)
        .col("Id", Kind::Ident)
        .wide_col("Source", Kind::Ident)
        .wide_col("From", Kind::Ident)
        .col("State", Kind::Status)
        .col("Body", Kind::Prose)
        .empty("Nothing waits.")
        .rows(rows)
        .render();
    if items.len() > page {
        let at = |n: usize| format!("/inbox?skip={n}");
        let newer = (skip + page < items.len()).then(|| at(skip + page));
        let older = (skip > 0).then(|| at(skip.saturating_sub(page)));
        let pager =
            ui::pager(shown.len(), items.len(), "items", newer.as_deref(), older.as_deref());
        out.push(&pager);
    }
    out
}

/// Each agent of `items` (oldest first) with its count and its oldest
/// item's time, in the order of those times.
fn by_agent(items: &[(AgentName, read::InboxRow)]) -> Vec<(&str, (usize, Timestamp))> {
    let mut by: Vec<(&str, (usize, Timestamp))> = Vec::new();
    for (agent, w) in items {
        match by.iter_mut().find(|(a, _)| *a == agent.as_str()) {
            Some((_, (n, _))) => *n += 1,
            None => by.push((agent.as_str(), (1, w.ts))),
        }
    }
    by
}

/// `GET /inbox`.
pub(super) async fn inbox_page(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    Query(q): Query<Vec<(String, String)>>,
) -> Response {
    let range = charts::range_of(&q);
    let skip = skip_of(&q);
    let path = if skip == 0 { "/inbox".to_owned() } else { format!("/inbox?skip={skip}") };
    d.list(&user, &headers, &path, "Inbox", move |f, db| inbox(f, db, range, skip)).await
}

/// The `?skip=<n>` of the fleet inbox: the rows before its page.
pub(super) fn skip_of(q: &[(String, String)]) -> usize {
    q.iter().find(|(k, _)| k == "skip").and_then(|(_, v)| v.parse().ok()).unwrap_or(0)
}

/// The Alerts page's `<main>` from `db` (a reader) with its charts over
/// `range`, and `top` (HTML: a refused ack's error box) under its title.
pub(super) fn alerts_main(
    fleet: &Fleet,
    db: &FleetDb,
    range: Range,
    top: &str,
) -> Result<String, ErrorBody> {
    let now = fleet.clock().now();
    let back = i64::try_from(ALERTS_BACK.as_millis()).unwrap_or(i64::MAX);
    let since = Some(Timestamp(now.as_millis().saturating_sub(back)));
    let which = listing::Which { since, open: true, limit: 1000 };
    let mut rows = listing::rows(db.db(), which).map_err(|e| error_body(&e))?;
    rows.reverse();
    let open = rows.iter().filter(|r| r.is_open()).count();
    let lead = format!(
        "{open} open. Acknowledged alerts and procedure pushes of the last 24 h are listed too."
    );
    let mut main = format!(
        "{}{top}{}",
        ui::block::h1("Alerts"),
        para(Some("open-count"), Look::Gray, &Text::new().text(&lead))
    );
    main.push_str(&charts::alerts(db, &Ranged::new(fleet, db, range)?)?);
    main.push_str(alerts_table(&rows, now).as_str());
    let _ = writeln!(main, "{}", forms::ack_bar(BACK));
    Ok(main)
}

/// The Alerts page's table (`alerts`), newest first, as the Fleet page's
/// (`alerts`): an open alert's row red with its checkbox (the head's
/// selects them all) and its Ack, an acknowledged one's code gray and
/// who acked it; a push links its procedure and has no ack. On a phone its
/// rows are blocks (`stack`): checkbox, agent, code and Ack, then the text.
/// A read-only operator gets no checkbox, no select column and no Ack
/// (`fleetd/auth.md`, "Writes").
fn alerts_table(rows: &[listing::Row], now: Timestamp) -> ui::Html {
    let writes = ui::limits::writes();
    let rows = rows.iter().map(|r| {
        let seq = r.seq;
        let (state, code, ack, select) = match (&r.push, &r.acked) {
            (Some(_), _) => (None, Html::text(&r.code), Value::Absent, Value::Text(String::new())),
            (None, Some(k)) => {
                let note = if k.note.is_empty() { String::new() } else { format!(": {}", k.note) };
                let by = Value::Text(format!("{} {}{note}", k.by, time(k.at)));
                (None, code_cell(&r.code, false), by, Value::Text(String::new()))
            }
            (None, None) => (
                Some(RowState::Bad),
                code_cell(&r.code, true),
                forms::ack_ids(&[seq], BACK).into(),
                forms::ack_box(seq).into(),
            ),
        };
        let who = match &r.push {
            Some(p) => link(
                &format!("/procedures/{}", p.procedure),
                r.agent.as_deref().unwrap_or_default(),
            ),
            None => agent_cell(r.agent.as_deref()),
        };
        let mut row = Row::new().id(format!("alert-{seq}")).state(state);
        if writes {
            row = row.cell(select);
        }
        row = row.cell(when_html(r.ts, now)).cell(who).cell(code).cell(cell_text(&r.text));
        if writes {
            row = row.cell(ack);
        }
        row.cell(r.delivery.state.as_str()).cell(seq.to_string())
    });
    let mut table = Table::new(Some("alerts")).stack();
    if writes {
        table = table.select_col("ack");
    }
    table = table
        .wide_col("Raised", Kind::Time)
        .col("Agent", Kind::Ident)
        .col("Code", Kind::Ident)
        .col("Text", Kind::Prose);
    if writes {
        table = table.col("Ack", Kind::Status);
    }
    table
        .wide_col("Delivery", Kind::Status)
        .wide_col("Seq", Kind::Num)
        .empty("No alerts.")
        .rows(rows)
        .render()
}

/// `GET /alerts`.
pub(super) async fn alerts_page(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    Query(q): Query<Vec<(String, String)>>,
) -> Response {
    let range = charts::range_of(&q);
    d.list(&user, &headers, BACK, "Alerts", move |f, db| alerts_main(f, db, range, "")).await
}

#[derive(Deserialize)]
pub(super) struct Before {
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    days: Option<String>,
}

pub(super) fn events(
    fleet: &Fleet,
    db: &FleetDb,
    before: Option<Seq>,
    range: Range,
) -> Result<String, ErrorBody> {
    let limit = fleet.settings().page_events;
    let rows = db.newest(before, limit).map_err(|e| error_body(&e))?;
    let zone = Zone::utc();
    let lead = Text::new()
        .text("fleetd's own log (")
        .code("fleet_events")
        .text("): operator actions, alerts, budgets, definitions, holds.");
    let mut main = format!("{}{}", ui::block::h1("Fleet events"), para(None, Look::Gray, &lead));
    main.push_str(&charts::events(db, &Ranged::new(fleet, db, range)?)?);
    main.push_str(
        LogBlock::new("events")
            .follow()
            .by()
            .lines(rows.iter().map(|e| {
                let event = logline::fleet(e, &zone);
                // A fleet event has no page: a cut detail opens its payload.
                let more = event.is_cut().then(|| e.payload.clone());
                Line { id: format!("event-{}", e.seq), event, ts: e.ts, href: None, more }
            }))
            .render()
            .as_str(),
    );
    match rows.last() {
        Some(last) if rows.len() >= limit as usize => {
            let older = Text::new().link_id(
                "older",
                &format!("/events?before={}", last.seq),
                "Older events",
            );
            main.push_str(para(None, Look::Small, &older).as_str());
        }
        _ => {}
    }
    Ok(main)
}

/// `GET /events`.
pub(super) async fn events_page(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    Query(q): Query<Before>,
) -> Response {
    let before = q.before.and_then(|b| b.parse().ok()).map(Seq);
    let range = Range::parse(q.days.as_deref());
    let path = before.map_or_else(|| "/events".to_owned(), |b| format!("/events?before={b}"));
    d.list(&user, &headers, &path, "Events", move |f, db| events(f, db, before, range)).await
}

pub(super) fn definitions(fleet: &Fleet, db: &FleetDb) -> Result<String, ErrorBody> {
    let now = fleet.clock().now();
    let mut rows = Vec::new();
    for agent in agents(db)? {
        let latest = definitions::latest(db.db(), &agent)
            .map_err(|e| ErrorBody::new(e.code(), e.to_string(), e.hint()))?;
        let running = replica::running(&replica::file(fleet.data(), agent.as_str())).ok().flatten();
        let m = &latest.meta;
        let drift = running.is_none_or(|r| r < m.version);
        let href = agent_href(agent.as_str());
        let latest = link(&format!("{href}/harness"), &format!("v{}", m.version));
        rows.push(
            Row::new()
                .id(format!("def-{agent}"))
                .state(drift.then_some(RowState::Warn))
                .cell(link(&href, agent.as_str()))
                .cell(running.map(|r| format!("v{r}")))
                .cell(latest)
                .cell(when_html(m.saved_at, now))
                .cell(m.saved_by.as_str())
                .cell(m.comment.as_str()),
        );
    }
    let table = Table::new(Some("definitions"))
        .stack()
        .col("Agent", Kind::Ident)
        .col("Running", Kind::Ident)
        .col("Latest", Kind::Ident)
        .wide_col("Saved", Kind::Time)
        .wide_col("By", Kind::Ident)
        .wide_col("Comment", Kind::Prose)
        .rows(rows);
    Ok(format!("{}{}", ui::block::h1("Definitions"), table.render()))
}

/// `GET /definitions`.
pub(super) async fn definitions_page(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
) -> Response {
    d.list(&user, &headers, "/definitions", "Definitions", definitions).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_of_today_and_an_older_one_have_one_form() {
        let now = Timestamp(86_400_000 + 3_600_000);
        let today = "<span title=\"1970-01-02 00:00 +00:00\">01-02 00:00:07</span>";
        assert_eq!(when_html(Timestamp(86_407_000), now).as_str(), today);
        let older = "<span title=\"1970-01-01 23:59 +00:00\">01-01 23:59:59</span>";
        assert_eq!(when_html(Timestamp(86_399_000), now).as_str(), older);
    }
}
