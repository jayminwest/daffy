//! Live updates (`fleetd/dashboard.md`, "Live updates"): each page's
//! stream, its path plus `/stream` (`/stream` for the Fleet page), and
//! `/static/dash.js`, the one script, which applies the stream's patches.
//!
//! A stream renders its page with the page's own functions, at once and
//! after each change of a watch its page reads ([`crate::changes`]):
//! `fleet.db`, and the agent's replica or every replica. It sends one SSE
//! `patch` per part that changed since it last sent it ([`parts`]): the
//! menu's counts on every page, the role, the counts, `state.md` and the
//! running version (`heads::LIVE`) of the agent's heading and sub-menu on
//! each of an agent's pages, and the page's parts below.
//!
//! | page | replaced | by row | new items on top |
//! |---|---|---|---|
//! | `/` | each summary tile's number, the budget and kill switch forms, phone lists, open alerts, agent count | agents | |
//! | `/agents/<a>`, `/log`, `/context`, `/model`, `/tools` | each `AgentPage`'s parts (`pages`) | | its list |
//! | `/agents/<a>/trigger` | woke on, transcript, send box note, summary, envelope, items, timers, channels, fields | | |
//! | `/agents/<a>/harness` | runtime, loop, hooks, plug-ins, fields, summary, versions, other agents | | |
//! | `/inbox` | the count, waiting by agent | the table | |
//! | `/alerts`, `/definitions` | the count | the table | |
//! | `/releases` | the agents' builds | | |
//! | `/events` | | | events |
//! | `/tools` | backends | catalog | |
//! | `/agents/<a>/children` | the table | | |
//! | `/agents/<a>/children/<c>`, each of its pages | each `AgentPage`'s parts (`pages::CHILD`) | | its list |
//! | `/procedures`, `/procedures/<p>`, `…/runs`, `/runs/<id>`, its calls | each `procs::Live`'s parts | | |
//! | `/runs/<id>/calls/<c>/context`, `/model`, `/tools` | each `AgentPage`'s parts (`pages::CALL`), on the run's tree | | |
//!
//! The children pages wake on the agent's tree: a child's status is in
//! its parent's replica, its steps in its own. The definition page wakes
//! on every replica: the other agents' running versions are in theirs.
//! The `children` module routes the children pages' streams
//! ([`children_stream`]), since one path holds every child. The other
//! agent pages wake on the agent's replica alone, so their Children (n)
//! shows a grandchild (a subagent's subsession) at the next change of that
//! replica or of `fleet.db`. A page that does not wake on every replica
//! shows the menu's inbox count of the other agents at its next wake.
//!
//! An event page and a files page get only the menus: an event does not
//! change, and the files page's parts are a `daffy-exe-api` call to the
//! agent's VM (ssh, up to its 35 s timeout), too dear for each wake of
//! every `fleet.db` write; a reload reads the VM again. A page with
//! `before` (paged back) gets no new items. A followed list's patches
//! carry `id: <cursor>`, its newest seq; a reconnect's `Last-Event-ID`
//! (or `after` from dash.js, the page's newest item) resumes after it, so
//! no item is lost or sent twice. A `: ping` comment, and a `ping` event
//! that dash.js can see, go out every `dashboard.ping`.

mod parts;

use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use daffy_core::Seq;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::dashboard::Subject;
use daffy_core::fleet::dashboard::charts::Range;
use daffy_core::fleet::{AgentName, FleetDb, dashboard, supervision};
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior};

use self::parts::{Follow, Patch, Sent, Spec};
use super::children::{self, Target};
use super::heads::{self, Tab};
use super::page::{self, Head, Nav, Theme};
use super::pages::AgentPage;
use super::{
    Dash, charts, definition, fleet_page, inbox, lists, not_found, procs, releases, tools, ui,
    views,
};
use crate::Fleet;
use crate::changes::Reads;
use crate::features::auth::Operator;
use crate::fleet::error_body;

/// `/static/dash.js` (`fleetd/dashboard.md`, "Live updates").
const SCRIPT: &str = include_str!("../dash.js");

/// The least time between two renders of one stream: a burst of writes is
/// one patch, well within the second of invariant 3.
const GAP: Duration = Duration::from_millis(250);

/// The routes of this module, for the dashboard's router.
pub(super) fn routes() -> Router<Dash> {
    Router::new()
        .route(page::SCRIPT, get(script))
        .route("/stream", get(fleet_stream))
        .route("/inbox/stream", get(inbox_stream))
        .route("/alerts/stream", get(alerts_stream))
        .route("/events/stream", get(events_stream))
        .route("/definitions/stream", get(definitions_stream))
        .route("/releases/stream", get(releases_stream))
        .route("/agents/{agent}/trigger/stream", get(agent_inbox_stream))
        .route("/agents/{agent}/harness/stream", get(definition_stream))
        .route("/agents/{agent}/context/files/stream", get(files_stream))
        .route("/tools/stream", get(tools_stream))
        .route("/agents/{agent}/events/{seq}/stream", get(event_stream))
}

async fn script() -> Response {
    let js = HeaderValue::from_static("text/javascript; charset=utf-8");
    (StatusCode::OK, [(CONTENT_TYPE, js)], SCRIPT).into_response()
}

/// The parts replaced on the Fleet page.
const FLEET_PARTS: &[&str] = &[
    "tile-upstream-down",
    "tile-agents",
    "tile-cost",
    "fleet-budget",
    "tile-calls",
    "tile-cache",
    "tile-lag",
    "kill-switch",
    "kill-form",
    "phone-fleet",
    "open-alerts-title",
    "open-alerts",
    "agents-title",
];

/// A page that has a stream.
#[derive(Clone)]
enum Page {
    /// With its charts' range: the agents table's `Steps / day`.
    Fleet(Range),
    /// One of the pages of `pages`, an agent's or a child's, with its
    /// query.
    Of(&'static AgentPage, Subject, Vec<(String, String)>),
    /// With its items' and messages' pages.
    AgentInbox(AgentName, inbox::Paged),
    /// An agent's Harness page, its versions before the version given.
    Definition(AgentName, Option<u64>),
    /// With its charts' range and the items' `?skip=`.
    Inbox(Range, usize),
    Alerts(Range),
    Events {
        before: Option<Seq>,
        range: Range,
    },
    Definitions,
    /// `/tools` with its catalog search.
    Tools(String),
    Children(AgentName),
    /// Only the menus: an event.
    Counts(AgentName),
    /// Only the menus: the files page.
    Files(AgentName),
    /// The Releases page: the agents' builds, and the menu's counts.
    Releases,
    /// A procedures page (`procs`).
    Procs(procs::Live),
}

impl Page {
    /// The replicas the page reads.
    fn reads(&self) -> Reads<'_> {
        match self {
            // A child's: its status is in its parent's replica.
            Self::Of(_, s, _) if s.child.is_some() => Reads::Tree(s.agent.as_str()),
            Self::Of(_, Subject { agent, .. }, _)
            | Self::AgentInbox(agent, _)
            | Self::Counts(agent)
            | Self::Files(agent) => Reads::One(agent.as_str()),
            // Every child of the agent, its status in its parent's replica.
            Self::Children(agent) => Reads::Tree(agent.as_str()),
            // The other agents' running versions are in their replicas.
            Self::Definition(..)
            | Self::Fleet(_)
            | Self::Inbox(..)
            | Self::Alerts(_)
            | Self::Events { .. }
            | Self::Definitions
            | Self::Releases
            | Self::Tools(_)
            | Self::Procs(_) => Reads::All,
        }
    }

    /// Whether the page has an agent's title line and tabs ([`heads::agent_head`]).
    fn has_agent_menu(&self) -> bool {
        matches!(self.reads(), Reads::One(_) | Reads::Tree(_))
            || matches!(self, Self::Definition(..))
    }

    fn spec(&self, page_events: u32) -> Spec {
        let follow = |id, prefix| Some(Follow { id, prefix, page: page_events as usize });
        let (replace, rows, follow): (&[_], &[_], _) = match self {
            Self::Fleet(_) => (FLEET_PARTS, &[("agents", "agent-")], None),
            Self::Of(page, _, query) => {
                let paged = query.iter().any(|(k, _)| k == "before");
                let follow = page.follow.as_ref().filter(|_| !paged).map(|f| Follow {
                    id: f.id,
                    prefix: f.prefix,
                    page: f.page.unwrap_or(page_events as usize),
                });
                (page.parts, &[], follow)
            }
            Self::AgentInbox(..) => (
                &[
                    "transcript",
                    "send-hint",
                    "inbox-summary",
                    "envelope",
                    "items",
                    "timers",
                    "woke",
                    "channels",
                    "fields",
                ],
                &[],
                None,
            ),
            Self::Definition(..) => (
                &[
                    "harness-runtime",
                    "harness-loop",
                    "harness-hooks",
                    "harness-plugins",
                    "fields",
                    "def-summary",
                    "versions",
                    "def-others",
                ],
                &[],
                None,
            ),
            Self::Inbox(..) => (&["waiting", "by-agent"], &[("inbox", "item-")], None),
            Self::Alerts(_) => (&["open-count"], &[("alerts", "alert-")], None),
            Self::Events { before, .. } => {
                (&[], &[], before.is_none().then(|| follow("events", "event-")).flatten())
            }
            Self::Definitions => (&[], &[("definitions", "def-")], None),
            Self::Releases => (&["releases-build", "releases-agents"], &[], None),
            Self::Tools(_) => (&["backends"], &[("catalog", "tool-")], None),
            Self::Children(_) => (&["children"], &[], None),
            Self::Counts(_) | Self::Files(..) => (&[], &[], None),
            Self::Procs(p) => (p.parts(), &[], None),
        };
        let mut replace: Vec<String> = replace.iter().map(|id| (*id).to_owned()).collect();
        if let Self::Of(page, s, _) = self
            && page.controls
        {
            // `forms::agent_controls`: the pause, resume and kill buttons.
            replace.push(format!("controls-{}", crate::html::escape(s.agent.as_str())));
        }
        replace.extend(["inbox-count".to_owned(), "alert-count".to_owned()]);
        if self.has_agent_menu() {
            replace.extend(heads::LIVE.map(str::to_owned));
        }
        Spec { replace, rows: rows.to_vec(), follow }
    }

    /// The page's `<main>`, by the page's own render.
    fn main(&self, fleet: &Fleet, db: &FleetDb) -> Result<String, ErrorBody> {
        Ok(match self {
            Self::Fleet(range) => fleet_page::main(fleet, db, *range, "")?,
            // A child that is gone: an empty page, as a deleted agent's.
            Self::Of(page, s, query) => (page.main)(fleet, db, s, query)?.unwrap_or_default(),
            Self::AgentInbox(name, at) => inbox::main(fleet, db, name, *at, None)?,
            Self::Definition(name, before) => {
                let s = definition::sources(fleet, name, None, (*before, Range::default()))
                    .map_err(|e| definition::body(&e))?;
                definition::render(name.as_str(), &s, None, &definition::Note::None)
            }
            Self::Inbox(range, skip) => lists::inbox(fleet, db, *range, *skip)?,
            Self::Alerts(range) => lists::alerts_main(fleet, db, *range, "")?,
            Self::Events { before, range } => lists::events(fleet, db, *before, *range)?,
            Self::Definitions => lists::definitions(fleet, db)?,
            Self::Releases => releases::main(fleet, db)?,
            Self::Tools(query) => tools::main(fleet, db, query, "")?,
            Self::Children(name) => children::main(fleet, db, name)?,
            Self::Counts(name) => agent_menu(fleet, db, name)?,
            Self::Files(name) => {
                let status = views::agent_status(fleet, db, name);
                heads::agent_head(
                    name.as_str(),
                    &views::agent_head(fleet, name)?,
                    &status,
                    Tab::Files,
                )
            }
            // A procedure deleted: an empty page, as a deleted agent's.
            Self::Procs(p) => p.main(fleet, db)?.unwrap_or_default(),
        })
    }

    /// The whole page in the frame, as [`Dash::page`] renders it.
    fn render(&self, fleet: &Fleet) -> Result<String, ErrorBody> {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        let main = self.main(fleet, &db)?;
        let counts = dashboard::counts(db.db(), fleet.data()).ok();
        let head = Head {
            settings: fleet.settings(),
            now: fleet.clock().now(),
            theme: Theme::Dark,
            user: None,
        };
        Ok(page::render(&head, Some(&Nav { path: "", counts, chat: None }), "", &main))
    }
}

/// `agent`'s title line and tabs, for their live parts on a page whose
/// parts leave them out (an event).
fn agent_menu(fleet: &Fleet, db: &FleetDb, agent: &AgentName) -> Result<String, ErrorBody> {
    let status = views::agent_status(fleet, db, agent);
    Ok(heads::agent_head(agent.as_str(), &views::agent_head(fleet, agent)?, &status, Tab::Log))
}

/// The stream's start: `Last-Event-ID`, else `after` of the query.
fn cursor(headers: &HeaderMap, query: &[(String, String)]) -> Option<u64> {
    let header = headers.get("last-event-id").and_then(|v| v.to_str().ok());
    let after = query.iter().find(|(k, _)| k == "after").map(|(_, v)| v.as_str());
    header.or(after).and_then(|v| v.trim().parse().ok())
}

fn before(query: &[(String, String)]) -> Option<Seq> {
    query.iter().find(|(k, _)| k == "before").and_then(|(_, v)| v.parse().ok()).map(Seq)
}

/// The SSE answer: `page`'s patches from `sent` on, until the browser goes
/// or a stop starts.
fn stream(d: &Dash, page: Page, sent: Sent) -> Response {
    let (tx, rx) = mpsc::channel(16);
    ui::limits::spawn(run(d.fleet.clone(), page, sent, tx));
    Sse::new(Events(rx)).into_response()
}

/// The body: the events [`run`] sends.
struct Events(mpsc::Receiver<Event>);

impl futures_core::Stream for Events {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx).map(|e| e.map(Ok))
    }
}

fn patch_event(p: &Patch, cursor: Option<u64>) -> Event {
    let e = Event::default().event("patch").data(serde_json::to_string(p).unwrap_or_default());
    match cursor {
        Some(c) => e.id(c.to_string()),
        None => e,
    }
}

async fn run(fleet: Fleet, page: Page, mut sent: Sent, tx: mpsc::Sender<Event>) {
    let mut wake = fleet.changes().wake(page.reads());
    let spec = page.spec(fleet.settings().page_events);
    let every = fleet.settings().ping;
    let mut ping = tokio::time::interval_at(Instant::now() + every, every);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let at = Instant::now();
        let (f, p) = (fleet.clone(), page.clone());
        // A failed read sends nothing: the next change tries again.
        if let Ok(html) = crate::features::dashboard::blocking(move || p.render(&f)).await {
            for (patch, cursor) in sent.patches(&spec, &html) {
                if tx.send(patch_event(&patch, cursor)).await.is_err() {
                    return;
                }
            }
        }
        loop {
            tokio::select! {
                () = wake.changed() => break,
                _ = ping.tick() => {
                    let e = Event::default().comment("ping").event("ping").data("ping");
                    if tx.send(e).await.is_err() {
                        return;
                    }
                }
                () = tx.closed() => return,
                // The stream ends, so a stop does not wait for it; the
                // browser's `EventSource` reconnects.
                () = fleet.stopping() => return,
            }
        }
        tokio::time::sleep_until(at + GAP).await;
    }
}

/// The stream of `agent`'s children page (no `target`), of one of a
/// child's pages, or of a child's event or files page (the counts). The
/// `children` module has checked that the page exists.
pub(super) fn children_stream(
    d: &Dash,
    headers: &HeaderMap,
    query: Vec<(String, String)>,
    agent: AgentName,
    target: Option<Target>,
) -> Response {
    match target {
        None => stream(d, Page::Children(agent), Sent::after(None)),
        Some(Target::Page(child, page)) => {
            let sent = Sent::after(cursor(headers, &query));
            stream(d, Page::Of(page, Subject::of(child), query), sent)
        }
        Some(Target::Event(..) | Target::Files(..)) => {
            stream(d, Page::Counts(agent), Sent::after(None))
        }
    }
}

/// The stream of `page` of subject `s` (a run's agent call, `procs`),
/// resumed after `Last-Event-ID` or `after`.
pub(super) fn subject_stream(
    d: &Dash,
    headers: &HeaderMap,
    page: &'static AgentPage,
    s: Subject,
    query: Vec<(String, String)>,
) -> Response {
    let sent = Sent::after(cursor(headers, &query));
    stream(d, Page::Of(page, s, query), sent)
}

/// The stream of a procedures page.
pub(super) fn procs_stream(d: &Dash, page: procs::Live) -> Response {
    stream(d, Page::Procs(page), Sent::after(None))
}

/// `agent`'s stream of `page`, or the 404 page for an agent not in `agents`.
async fn agent_page(
    d: Dash,
    user: &daffy_core::fleet::auth::User,
    headers: &HeaderMap,
    uri: &Uri,
    agent: &str,
    page: impl FnOnce(AgentName) -> Page,
    sent: Sent,
) -> Response {
    let name = AgentName::parse(agent).ok();
    let known = match name.clone() {
        Some(n) => d.read(move |db| Ok(supervision::agents(db)?.contains(&n.to_string()))).await,
        None => Ok(false),
    };
    match (known, name) {
        (Ok(true), Some(name)) => stream(&d, page(name), sent),
        (Ok(_), _) => not_found(&d.fleet, user, headers, uri).await,
        (Err(e), _) => d.failed(user, headers, uri.path(), &e).await,
    }
}

type Q = Query<Vec<(String, String)>>;

async fn fleet_stream(State(d): State<Dash>, _: Operator, Query(q): Q) -> Response {
    stream(&d, Page::Fleet(charts::range_of(&q)), Sent::after(None))
}

async fn inbox_stream(State(d): State<Dash>, _: Operator, Query(q): Q) -> Response {
    stream(&d, Page::Inbox(charts::range_of(&q), lists::skip_of(&q)), Sent::after(None))
}

async fn alerts_stream(State(d): State<Dash>, _: Operator, Query(q): Q) -> Response {
    stream(&d, Page::Alerts(charts::range_of(&q)), Sent::after(None))
}

async fn definitions_stream(State(d): State<Dash>, _: Operator) -> Response {
    stream(&d, Page::Definitions, Sent::after(None))
}

async fn releases_stream(State(d): State<Dash>, _: Operator) -> Response {
    stream(&d, Page::Releases, Sent::after(None))
}

async fn tools_stream(State(d): State<Dash>, _: Operator, Query(q): Q) -> Response {
    let query = q.iter().find(|(k, _)| k == "q").map_or("", |(_, v)| v.trim());
    stream(&d, Page::Tools(query.to_owned()), Sent::after(None))
}

async fn events_stream(
    State(d): State<Dash>,
    _: Operator,
    headers: HeaderMap,
    Query(q): Q,
) -> Response {
    let page = Page::Events { before: before(&q), range: charts::range_of(&q) };
    stream(&d, page, Sent::after(cursor(&headers, &q)))
}

async fn agent_inbox_stream(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(a): Path<String>,
    Query(q): Q,
) -> Response {
    let page = move |agent| Page::AgentInbox(agent, inbox::Paged::of(&q));
    agent_page(d, &user, &headers, &uri, &a, page, Sent::after(None)).await
}

async fn definition_stream(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(a): Path<String>,
) -> Response {
    let paged = definition::before(&uri);
    let page = move |agent| Page::Definition(agent, paged);
    agent_page(d, &user, &headers, &uri, &a, page, Sent::after(None)).await
}

async fn files_stream(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(a): Path<String>,
) -> Response {
    agent_page(d, &user, &headers, &uri, &a, Page::Files, Sent::after(None)).await
}

async fn event_stream(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path((a, _)): Path<(String, String)>,
) -> Response {
    agent_page(d, &user, &headers, &uri, &a, Page::Counts, Sent::after(None)).await
}

/// The stream of `page` of agent `a` (`pages`), with its query; a
/// reconnect resumes its list after `Last-Event-ID` or `after`.
pub(super) async fn page_stream(
    page: &'static AgentPage,
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(a): Path<String>,
    Query(q): Q,
) -> Response {
    let sent = Sent::after(cursor(&headers, &q));
    let of = move |agent| Page::Of(page, Subject { agent, child: None }, q);
    agent_page(d, &user, &headers, &uri, &a, of, sent).await
}
