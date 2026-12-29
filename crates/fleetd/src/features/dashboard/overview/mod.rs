//! The agent's Overview (`fleetd/dashboard.md`, "Overview"; M9),
//! `GET /agents/<a>` (artboard `Overview`): the open alerts (a poisoned
//! step's with "Clear poisoned step"), the summary grid beside the Control
//! fieldset (`forms`), one cell per primitive (`cells`, from the five
//! views of `primitives`), and the last log lines with the link to the
//! log. Below 700 px the cells show their first two facts, and the page ends with the send box (artboard
//! `PhoneAgent`, `inbox`). Each cell is a part of the page's stream.

pub(super) mod cells;

use daffy_core::control::ErrorBody;
use daffy_core::fleet::dashboard::Subject;
use daffy_core::fleet::dashboard::charts::Range;
use daffy_core::fleet::dashboard_channel::SendRefusal;
use daffy_core::fleet::supervision::Status;
use daffy_core::fleet::{AgentName, FleetDb};
use daffy_core::replica::{self, read};
use daffy_core::timefmt;

use super::charts::{self, Ranged};
use super::fleet_page::{self, alerts_cell, cache_cell, cost_cell, def_cell, last_cells};
use super::forms::{self, AgentState};
use super::heads::{self, Tab};
use super::pages::{AgentPage, Follows, Pairs};
use super::ui::block::{Show, heading, section};
use super::ui::chart::range::range_line;
use super::ui::inline::Tone;
use super::ui::kv::{Item, KeyValues};
use super::ui::notice::{Line, Look, para};
use super::ui::table::RowState;
use super::ui::{self, Html, Kind, Value};
use super::views::{self, AgentView};
use super::{agent, agent_href, alerts, inbox, primitives, who};
use crate::Fleet;

/// The log lines the Overview shows.
const LINES: u32 = 10;

/// The Overview, `/agents/<a>`.
pub(super) const PAGE: AgentPage = AgentPage {
    tab: Tab::Overview,
    main: page_main,
    parts: &[
        "alert-boxes",
        "summary",
        "cells-error",
        "cell-context",
        "cell-model",
        "cell-trigger",
        "cell-tools",
        "cell-harness",
    ],
    controls: true,
    follow: Some(Follows { id: "log", prefix: "ev-", page: Some(LINES as usize) }),
};

fn page_main(
    fleet: &Fleet,
    db: &FleetDb,
    s: &Subject,
    q: &Pairs,
) -> Result<Option<String>, ErrorBody> {
    main(fleet, db, &s.agent, charts::range_of(q), "").map(Some)
}

/// The summary's status: in capitals and bold, in the color of its row on
/// the Fleet page (blue while working). A wait names its upstream and age.
pub(super) fn status_cell(status: &Status, now: daffy_core::Timestamp) -> Line {
    if let Status::Waiting(w) = status {
        return Line::new().bold(&format!("WAITING on {}", fleet_page::wait_cell(w, now)));
    }
    let text = status.to_string().to_uppercase();
    match fleet_page::tone(status) {
        (Some(RowState::Bad), _) => Line::new().bold_tone(&text, Tone::Red),
        (Some(RowState::Warn), _) => Line::new().bold_tone(&text, Tone::Amber),
        _ if matches!(status, Status::Working) => Line::new().bold_tone(&text, Tone::Blue),
        _ => Line::new().bold(&text),
    }
}

/// The summary's fields a phone shows (artboard `PhoneAgent`); the others
/// are `wide`, and the sub-menu and the alert boxes show their gist.
const NARROW: [&str; 8] =
    ["Status", "Waiting", "VM", "Seq", "Cost, 24 h", "Held", "Stopped", "Rejected"];

/// The summary (`summary`): the agent's fields as a key-value list, those
/// not in [`NARROW`] hidden on a phone.
fn summary(v: &AgentView, now: daffy_core::Timestamp) -> Html {
    let r = &v.row;
    let u = &r.view.usage;
    let (kind, age) = last_cells(r.last.as_ref(), now);
    let agentd = r.view.started.as_ref().map_or_else(
        || "-".to_owned(),
        |(ts, binary)| format!("{binary}, started {}", timefmt::relative(*ts, now)),
    );
    let cache = match u.cache_hit_rate() {
        Some(rate) => {
            let s = if u.calls == 1 { "" } else { "s" };
            format!("{} over {} call{s}", cache_cell(Some(rate)), u.calls)
        }
        None => "-".to_owned(),
    };
    let text = |label, kind, value: String| (label, kind, Value::from(value));
    let mut items = vec![
        ("Status", Kind::Status, Value::from(Html::from(status_cell(&r.view.status, now)))),
        text("VM", Kind::Ident, r.view.vm.clone().unwrap_or_else(|| "-".into())),
        text(
            "Seq",
            Kind::Ident,
            format!(
                "{} (replicated {}, lag {})",
                r.view.agent_seq, r.view.replicated_seq, r.view.lag
            ),
        ),
        text("agentd", Kind::Code, agentd),
        text("Definition", Kind::Status, def_cell(r.view.running, r.view.latest)),
        text("Last event", Kind::Status, format!("{kind} {age}")),
        text("Cost, 24 h", Kind::Status, cost_cell(u.cost_micros, r.daily_cost)),
        text(
            "Tokens, 24 h",
            Kind::Status,
            format!("{} in, {} out", u.input_tokens, u.output_tokens),
        ),
        text("Cache hit, 24 h", Kind::Status, cache),
        text("Inbox", Kind::Status, r.inbox.to_string()),
        text("Alerts", Kind::Prose, alerts_cell(&r.alerts)),
    ];
    if let Status::Waiting(w) = &r.view.status {
        let tries = fleet_page::tries(w);
        let next = fleet_page::next_try();
        items.insert(1, text("Waiting", Kind::Status, format!("{tries}, next try {next}")));
    }
    for (label, why) in
        [("Held", &r.view.held), ("Stopped", &r.view.stopped), ("Rejected", &r.view.rejected)]
    {
        if let Some(why) = why {
            items.push(text(label, Kind::Prose, why.clone()));
        }
    }
    let items = items.into_iter().map(|(label, kind, value)| {
        let item = Item::new(label, kind, value);
        if NARROW.contains(&label) { item } else { item.wide() }
    });
    KeyValues::new(Some("summary")).items(items).render()
}

/// The five cells, from `s`'s views (`status` the one fleetd gives it),
/// each under its small chart over `range` and after the range line, or
/// why there are none: no definition loaded yet, or a read that failed
/// (its error box).
pub(super) fn cells(
    fleet: &Fleet,
    db: &FleetDb,
    s: &Subject,
    status: Option<Status>,
    range: Range,
) -> String {
    let now = fleet.clock().now();
    let base = who::base(s);
    let read = primitives::open(fleet, s.clone()).and_then(|o| match o {
        Some(o) => {
            let all = primitives::all(db, &o, status, now)?;
            let r = Ranged::new(fleet, db, range)?;
            let minis = charts::overview::minis(db, o.store.db(), s, &r)?;
            Ok(Some((all, minis)))
        }
        None => Ok(None),
    });
    let (range, cells, error) = match read {
        Ok(Some((all, minis))) => (
            range_line(&base, range),
            cells::render(&base, &all.overview(), &minis, now),
            Html::default(),
        ),
        Ok(None) => {
            (Html::default(), cells::empty(&base, "No definition loaded yet."), Html::default())
        }
        Err(e) => (Html::default(), cells::empty(&base, "Cannot read it."), ui::notice::error(&e)),
    };
    range
        .then(&section(Some("cells-error"), Show::All, &error))
        .then(&ui::cells(&cells))
        .into_string()
}

/// "Recent log", wide only: the last lines of `log` and `more`, the link
/// to the whole log.
pub(super) fn recent_log(log: &Html, more: &Line) -> Html {
    let body = log.clone().then(&para(None, Look::Small, more));
    heading(None, Show::Wide, &Line::new().text("Recent log")).then(&section(
        None,
        Show::Wide,
        &body,
    ))
}

/// The agent's title line (with its status) and tabs.
fn head(agent: &str, v: &AgentView) -> String {
    heads::agent_head(agent, &v.head, &v.row.view.status, Tab::Overview)
}

/// The Overview's `<main>` from `db` (a reader), its charts over `range`,
/// with `top` (HTML: a refused action's error box) under its title. `GET /agents/<a>`, and
/// the page of a refused action on the agent.
pub(super) fn main(
    fleet: &Fleet,
    db: &FleetDb,
    name: &AgentName,
    range: Range,
    top: &str,
) -> Result<String, ErrorBody> {
    let v = views::agent_view(fleet, db, name)?;
    let path = replica::file(fleet.data(), name.as_str());
    let events = read::log_page(&path, &read::LogFilter::default(), None, LINES)
        .map_err(|e| views::replica_body(name.as_str(), &e))?;
    let agent = name.as_str();
    let now = fleet.clock().now();
    let back = agent_href(agent);
    let mut main = format!("{}{top}", head(agent, &v));
    main.push_str(&alerts::boxes(agent, &v.row.alerts, &v.poisoned, now, &back));
    let state = AgentState {
        held: v.row.view.held.is_some(),
        stopped: v.row.view.stopped.is_some(),
        paused: v.paused,
    };
    let left = summary(&v, now);
    let right = forms::agent_controls(agent, state, &back);
    main.push_str(ui::two_pane(&left, &right).as_str());
    let status = Some(v.row.view.status.clone());
    main.push_str(&cells(fleet, db, &primitives::subject(name), status, range));
    let more =
        Line::new().link(&heads::href(agent, Tab::Log), "Log").text(": every event, with filters.");
    main.push_str(recent_log(&agent::log(&back, &events, true), &more).as_str());
    let off = (!v.dashboard).then(|| SendRefusal::NotEnabled { agent: agent.to_owned() });
    main.push_str(inbox::phone_send_box(agent, off.as_ref()).as_str());
    Ok(main)
}
