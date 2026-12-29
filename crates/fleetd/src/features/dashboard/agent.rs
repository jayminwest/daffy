//! The agent's log page and one event (`fleetd/dashboard.md`, "Agent log
//! page"):
//!
//! - `GET /agents/<a>/log?group=<g>&kind=<k>&q=<text>&before=<seq>` ([`LOG`]): the
//!   open alerts (a poisoned step's with "Clear poisoned step"), one line
//!   with the status, seq and lag, the filter bar, and one page of the log,
//!   newest first. Each line is `daffy log`'s (`daffy_core::logline`, in a
//!   `ui::log` block), its seq a link to the event. `group` (a group of
//!   kinds, `KindGroup`), `kind` (each any number) and `q` (the search
//!   index) filter; `before` pages back by
//!   `dashboard.page_events`. The summary, the controls and the timers are
//!   the Overview's and the Trigger page's (M9).
//! - `GET /agents/<a>/events/<seq>`: the event as JSON in the wire
//!   encoding, and the first `dashboard.file_max` bytes of its blob.
//!
//! An agent not in `agents`, or an event the replica does not have, is the
//! 404 page.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use daffy_core::Seq;
use daffy_core::control::{ErrorBody, WireEvent};
use daffy_core::fleet::dashboard::Subject;
use daffy_core::fleet::definitions;
use daffy_core::fleet::{AgentName, FleetDb};
use daffy_core::log::{Event, EventKind, KindGroup};
use daffy_core::logline;
use daffy_core::replica::{self, read};
use daffy_core::timefmt::{self, Zone};

use super::heads::{self, Tab};
use super::page::query_value;
use super::pages::{AgentPage, Follows, Pairs};
use super::ui::log::{Line, LogBlock};
use super::ui::notice;
use super::views::{self, AgentView};
use super::{Dash, agent_href, alerts, not_found, overview, ui};
use crate::Fleet;
use crate::features::auth::Operator;
use crate::fleet::error_body;

/// `f` on a reader, for an agent in `agents`; `None` for any other name.
pub(super) async fn known<T: Send + 'static>(
    fleet: &Fleet,
    agent: String,
    f: impl FnOnce(&Fleet, &FleetDb, &AgentName) -> Result<T, ErrorBody> + Send + 'static,
) -> Result<Option<T>, ErrorBody> {
    let Ok(name) = AgentName::parse(&agent) else { return Ok(None) };
    let fleet = fleet.clone();
    crate::features::dashboard::blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        let known = definitions::is_agent(db.db(), &name)
            .map_err(|e| ErrorBody::new(e.code(), e.to_string(), e.hint()))?;
        if !known {
            return Ok(None);
        }
        f(&fleet, &db, &name).map(Some)
    })
    .await
}

/// The log page's filters: groups of kinds (`?group=`), single kinds
/// (`?kind=`) and the search text (`?q=`). An event matches when its
/// kind is in a group or is one of the kinds, and it has the text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Filters {
    pub groups: Vec<KindGroup>,
    pub kinds: Vec<String>,
    pub text: String,
}

impl Filters {
    /// The replica read's filter: the kinds of the groups and the single
    /// kinds, each once.
    fn read(&self) -> read::LogFilter {
        let mut kinds: Vec<String> = Vec::new();
        let grouped = self.groups.iter().flat_map(|g| g.kinds()).map(str::to_owned);
        for k in grouped.chain(self.kinds.iter().cloned()) {
            if !kinds.contains(&k) {
                kinds.push(k);
            }
        }
        read::LogFilter { kinds, text: self.text.clone() }
    }
}

/// The log page's filters, from its query.
pub(super) fn filter(query: &[(String, String)]) -> (Filters, Option<Seq>) {
    let known: Vec<&str> = EventKind::CURRENT.iter().map(|(k, _)| *k).collect();
    let mut f = Filters::default();
    let mut before = None;
    for (key, value) in query {
        match key.as_str() {
            // An unknown kind or group matches no event: it is left out.
            "kind" if known.contains(&value.as_str()) && !f.kinds.contains(value) => {
                f.kinds.push(value.clone());
            }
            "group" => {
                if let Some(g) = KindGroup::parse(value).filter(|g| !f.groups.contains(g)) {
                    f.groups.push(g);
                }
            }
            "q" => value.trim().clone_into(&mut f.text),
            "before" => before = value.parse().ok().map(Seq),
            _ => {}
        }
    }
    (f, before)
}

/// The query of the page with `f` and `before`.
pub(super) fn query(f: &Filters, before: Option<Seq>) -> String {
    let groups = f.groups.iter().map(|g| format!("group={}", g.name()));
    let kinds = f.kinds.iter().map(|k| format!("kind={}", query_value(k)));
    let mut parts: Vec<String> = groups.chain(kinds).collect();
    if !f.text.is_empty() {
        parts.push(format!("q={}", query_value(&f.text)));
    }
    if let Some(b) = before {
        parts.push(format!("before={b}"));
    }
    if parts.is_empty() { String::new() } else { format!("?{}", parts.join("&")) }
}

/// The filter bar: a checkbox a group of kinds that has any, the search
/// text, the place of dash.js's "Stop following", and every kind under
/// its group behind `single kinds`.
fn filters(href: &str, f: &Filters) -> String {
    let groups = KindGroup::ALL
        .into_iter()
        .map(|g| ui::filters::Group {
            value: g.name(),
            title: g.title(),
            on: f.groups.contains(&g),
            values: g.kinds().map(|k| (k, f.kinds.iter().any(|on| on == k))).collect(),
        })
        .filter(|g| !g.values.is_empty())
        .collect();
    ui::filters::bar(&ui::filters::Bar {
        action: href,
        group_key: "group",
        value_key: "kind",
        values_label: "single kinds",
        groups,
        text: &f.text,
        note: "Newest first, all kinds when none is checked. Click a seq for the raw event.",
        follow: true,
    })
    .into_string()
}

/// The log: one line per event, its seq a link to the event under `href`
/// (the log page's path); `follow`: new events go on top (a log that
/// has ended, a child's that ended, does not follow).
pub(super) fn log(href: &str, events: &[Event], follow: bool) -> ui::Html {
    let zone = Zone::utc();
    let block = LogBlock::new("log");
    let block = if follow { block.follow() } else { block };
    block
        .lines(events.iter().map(|e| Line {
            id: format!("ev-{}", e.seq),
            event: logline::agent(&WireEvent::of(e), &zone),
            ts: e.ts,
            href: Some(format!("{href}/events/{}", e.seq)),
            more: None,
        }))
        .render()
}

/// The status line under the alert boxes: status, seq and lag.
fn status_line(v: &AgentView, now: daffy_core::Timestamp) -> String {
    let view = &v.row.view;
    let line = notice::Line::new()
        .text("Status: ")
        .then(&overview::status_cell(&view.status, now))
        .text(&format!(
            ", seq {} (replicated {}), lag {}",
            view.agent_seq, view.replicated_seq, view.lag
        ));
    notice::para(Some("log-status"), notice::Look::Plain, &line).into_string()
}

/// The page's `<main>`.
fn render(
    agent: &str,
    v: &AgentView,
    events: &[Event],
    f: &Filters,
    full: bool,
    now: daffy_core::Timestamp,
) -> String {
    let href = heads::href(agent, Tab::Log);
    // Each form's way back: this page with its filters, at the newest.
    let back = format!("{href}{}", query(f, None));
    let mut main = heads::agent_head(agent, &v.head, &v.row.view.status, Tab::Log);
    main.push_str(&alerts::boxes(agent, &v.row.alerts, &v.poisoned, now, &back));
    main.push_str(&status_line(v, now));
    main.push_str(&filters(&href, f));
    main.push_str(log(&agent_href(agent), events, true).as_str());
    // A full page may have older events.
    if let Some(last) = events.last().filter(|_| full) {
        main.push_str(older(&format!("{href}{}", query(f, Some(last.seq)))).as_str());
    }
    main
}

/// The link to the log's next page, older events, at `href` (`a#older`).
pub(super) fn older(href: &str) -> ui::Html {
    notice::para(None, notice::Look::Plain, &notice::Line::new().link_id("older", href, "Older"))
}

/// The log page (M9; the M4 agent page, `/agents/<a>`, before).
pub(super) const LOG: AgentPage = AgentPage {
    tab: Tab::Log,
    main: log_main,
    parts: &["alert-boxes", "log-status"],
    controls: false,
    follow: Some(Follows { id: "log", prefix: "ev-", page: None }),
};

/// The log page's `<main>` from `db` (a reader): `name`'s alerts and the
/// log page of the query's filter and `before`.
fn log_main(
    fleet: &Fleet,
    db: &FleetDb,
    s: &Subject,
    q: &Pairs,
) -> Result<Option<String>, ErrorBody> {
    let name = &s.agent;
    let (filter, before) = filter(q);
    let view = views::agent_view(fleet, db, name)?;
    let events = views::log_page(fleet, name, &filter.read(), before)?;
    let full = events.len() >= fleet.settings().page_events as usize;
    Ok(Some(render(name.as_str(), &view, &events, &filter, full, fleet.clock().now())))
}

/// Where an event page links: its log page, and the pages of the events
/// before and after it, when the log has them.
pub(super) struct EventNav<'a> {
    /// The log page.
    pub log: &'a str,
    /// The path the event pages are under: `<events>/<seq>`.
    pub events: &'a str,
    pub prev: Option<Seq>,
    pub next: Option<Seq>,
}

impl EventNav<'_> {
    /// The events before and after `seq` that the replica at `path` has.
    pub(super) fn around(path: &std::path::Path, seq: Seq) -> (Option<Seq>, Option<Seq>) {
        let has = |s: Seq| read::event(path, s, 0).ok().flatten().map(|_| s);
        let prev = seq.get().checked_sub(1).filter(|s| *s > 0).and_then(|s| has(Seq(s)));
        (prev, has(Seq(seq.get() + 1)))
    }
}

/// An event page's `<main>` under its head: the way back to the log (the
/// page of the event) and to the events beside it, the event's seq, time,
/// kind, source and step, the event as JSON (its payload open) and each
/// blob's head.
pub(super) fn event_body(nav: &EventNav<'_>, event: &Event, blobs: &[read::Blob]) -> String {
    let wire = WireEvent::of(event);
    let json = serde_json::to_string_pretty(&wire).unwrap_or_default();
    let seq = event.seq.get();
    let mut back =
        notice::Line::new().link(&format!("{}?before={}", nav.log, seq + 1), "In the log");
    if let Some(p) = nav.prev {
        back =
            back.text(" · ").link(&format!("{}/{p}", nav.events), &format!("Previous: event {p}"));
    }
    if let Some(n) = nav.next {
        back = back.text(" · ").link(&format!("{}/{n}", nav.events), &format!("Next: event {n}"));
    }
    let time = timefmt::long(event.ts, &Zone::utc());
    let facts = ui::kv::KeyValues::new(Some("event-summary")).items([
        ui::kv::Item::new("Seq", ui::Kind::Num, seq.to_string()),
        ui::kv::Item::new("Time", ui::Kind::Time, time)
            .note(format!("ts {} (ms since the epoch)", event.ts.as_millis())),
        ui::kv::Item::new("Kind", ui::Kind::Ident, wire.kind.as_str()),
        ui::kv::Item::new("Source", ui::Kind::Ident, wire.source.to_string()),
        ui::kv::Item::new("Step", ui::Kind::Num, wire.step_id.map(|s| s.to_string())),
    ]);
    let mut main = notice::para(None, notice::Look::Plain, &back)
        .then(&facts.render())
        .then(&ui::block::section(Some("event"), ui::block::Show::All, &ui::json::event(&json)))
        .into_string();
    for b in blobs {
        let size = notice::Line::new().text(&format!("{} bytes", b.size));
        main.push_str(ui::block::h2(&format!("Blob {}", b.hash.as_str())).as_str());
        main.push_str(notice::para(None, notice::Look::Plain, &size).as_str());
        main.push_str(ui::json::blob(&b.head).as_str());
        if (b.head.len() as u64) < b.size {
            let warn = format!("truncated: the first {} of {} bytes", b.head.len(), b.size);
            let warn = notice::Line::new().text(&warn);
            main.push_str(notice::para(None, notice::Look::Warn, &warn).as_str());
        }
    }
    main
}

/// `GET /agents/<a>/events/<seq>`.
pub(super) async fn event_page(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path((agent, seq)): Path<(String, String)>,
) -> Response {
    let Ok(seq) = seq.parse::<u64>().map(Seq) else {
        return not_found(&d.fleet, &user, &headers, &uri).await;
    };
    let max = d.fleet.settings().file_max.0;
    let read = known(&d.fleet, agent, move |fleet, db, name| {
        let path = replica::file(fleet.data(), name.as_str());
        let found = read::event(&path, seq, max).map_err(|e| {
            ErrorBody::new("replica", format!("cannot read the replica of {name}: {e}"), None)
        })?;
        let around = EventNav::around(&path, seq);
        let head = views::agent_head(fleet, name)?;
        let status = views::agent_status(fleet, db, name);
        Ok(found.map(|found| (name.to_string(), (head, status), (found, around))))
    });
    let (name, (head, status), ((event, blobs), (prev, next))) = match read.await {
        Ok(Some(Some(found))) => found,
        Ok(_) => return not_found(&d.fleet, &user, &headers, &uri).await,
        Err(e) => return d.failed(&user, &headers, uri.path(), &e).await,
    };
    let mut main = heads::agent_head(&name, &head, &status, Tab::Event(seq.get()));
    let (log, events) = (heads::href(&name, Tab::Log), format!("{}/events", agent_href(&name)));
    let nav = EventNav { log: &log, events: &events, prev, next };
    main.push_str(&event_body(&nav, &event, &blobs));
    let title = format!("{name} event {seq}");
    d.page(&user, &headers, uri.path(), StatusCode::OK, &title, &main).await
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    fn pairs(q: &[(&str, &str)]) -> Vec<(String, String)> {
        q.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[test]
    fn the_filters_keep_known_kinds_and_go_back_into_the_older_link() {
        let q = pairs(&[
            ("group", "steps"),
            ("group", "nope"),
            ("group", "steps"),
            ("kind", "inbox_received"),
            ("kind", "nope"),
            ("kind", "inbox_received"),
            ("kind", "step_completed"),
            ("q", " deploy failed "),
            ("before", "x"),
        ]);
        let (f, before) = filter(&q);
        assert_eq!(f.groups, [KindGroup::Steps]);
        assert_eq!(f.kinds, ["inbox_received", "step_completed"]);
        // The read gets each kind once: the group's, then the single ones.
        let kinds = f.read().kinds;
        assert_eq!(kinds.iter().filter(|k| *k == "step_completed").count(), 1, "{kinds:?}");
        assert!(
            kinds.contains(&"step_started".to_owned())
                && kinds.ends_with(&["inbox_received".into()])
        );
        assert_eq!((f.text.as_str(), before), ("deploy failed", None));
        assert_eq!(filter(&pairs(&[("before", "40")])).1, Some(Seq(40)));
        assert_eq!(
            query(&f, Some(Seq(40))),
            "?group=steps&kind=inbox_received&kind=step_completed&q=deploy%20failed&before=40"
        );
        assert_eq!(query(&Filters::default(), None), "");
        assert_eq!(Filters::default().read(), read::LogFilter::default());
    }

    fn unescape(s: &str) -> String {
        s.replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&")
    }

    #[test]
    fn an_event_and_its_blob_read_as_structure_with_the_raw_text_one_click_away() {
        use daffy_core::Hash;
        use daffy_core::log::Source;
        use daffy_core::log::payloads::{EffectPolicy, StepKind, StepStarted, ToolCall};
        use serde_json::json;

        let code = (1..=80).fold(String::new(), |mut s, i| {
            let _ = writeln!(s, "// step {i}: {}", "x".repeat(70));
            s
        });
        let rows: Vec<_> = (1..=15).map(|i| json!({"id": i, "notes": "n".repeat(80)})).collect();
        let input = json!({"code": code, "args": serde_json::to_string(&rows).unwrap()});
        let call = ToolCall { model_step: Seq(1), tool_use_id: "tu-1".into() };
        let started = StepStarted {
            kind: StepKind::Tool { name: "codemode".into(), call },
            input,
            policy: EffectPolicy::Rerun,
            attempt: 1,
        };
        let event = Event {
            seq: Seq(5),
            ts: daffy_core::Timestamp(0),
            kind: EventKind::StepStarted(started),
            source: Source::new(Source::AGENTD),
            step_id: Some(Seq(5)),
        };
        let bytes = serde_json::to_vec(&json!({"events": rows})).unwrap();
        let size = bytes.len() as u64;
        let blobs = [read::Blob { hash: Hash::of(&bytes), size, head: bytes }];
        let nav = EventNav {
            log: "/agents/pm/log",
            events: "/agents/pm/events",
            prev: Some(Seq(4)),
            next: None,
        };
        let html = event_body(&nav, &event, &blobs);
        // The way back, the event before it, and its facts.
        assert!(html.contains("<a href=\"/agents/pm/log?before=6\">In the log</a> · <a href=\"/agents/pm/events/4\">Previous: event 4</a></p>"), "{html}");
        assert!(!html.contains("Next: event"), "{html}");
        assert!(html.contains("ts 0 (ms since the epoch)"), "{html}");
        assert!(html.contains("Thu 1 Jan 1970 00:00:00 UTC"), "{html}");
        // The multi-line string is a text block of its real lines, closed.
        let text = "<span class=\"id\">code</span>: <span class=\"gray\">text, ";
        assert!(html.contains(text), "{html}");
        let lines =
            format!("<pre class=\"code\">// step 1: {x}\n// step 2: {x}\n", x = "x".repeat(70));
        assert!(html.contains(&lines), "{html}");
        // The JSON in a string is a nested value, closed.
        let nested = "<span class=\"id\">args</span>: <span class=\"gray\">JSON in a string, ";
        assert!(html.contains(nested), "{html}");
        assert!(html.contains("<span class=\"id\">notes</span>: <span class=\"code\">"), "{html}");
        // The raw block holds the event as text that parses to the same event.
        let (_, rest) = html.split_once("<details class=\"raw\"><summary>raw JSON (").unwrap();
        let (_, rest) = rest.split_once("<pre class=\"code\">").unwrap();
        let (raw, _) = rest.split_once("</pre>").unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&unescape(raw)).unwrap();
        assert_eq!(parsed, serde_json::to_value(WireEvent::of(&event)).unwrap());
        // The blob is a JSON view too, and nothing is a bare pre.
        assert_eq!(html.matches("<div class=\"json\">").count(), 2, "{html}");
        assert_eq!(html.matches("<details class=\"raw\">").count(), 2, "{html}");
        assert!(!html.contains("<pre>") && !html.contains("<pre id"), "{html}");
    }
}
