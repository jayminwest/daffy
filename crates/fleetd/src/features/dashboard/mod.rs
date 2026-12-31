//! The dashboard (`fleetd/dashboard.md`): the operator's web page on port
//! 8000. Every request has passed `features::auth`, so each handler takes
//! [`Operator`]. The reads are `daffy_core::fleet::dashboard` and the core
//! modules `daffy` also calls; this module only renders and translates.
//!
//! - `ui`: the components (`fleetd/dashboard-design.md`): the one place
//!   that writes their markup and class names; a page gives data and each
//!   value's kind.
//! - `page`: the frame of every page (header, menu with the counts,
//!   stylesheet; its markup is `ui::frame`'s). Each page renders its
//!   `<main>` and calls `Dash::page`.
//! - `heads`: the start of an agent's or a child's `<main>` (breadcrumb,
//!   heading, the agent's menu), and each agent page's path (`Tab`).
//! - `pages`: an agent's pages as data, each one module with its
//!   `AgentPage`, and their routes and streams: the Overview
//!   (`overview`, `GET /agents/<a>`: the summary, the controls and one cell
//!   per primitive), the log (`agent`, `/agents/<a>/log`), Context
//!   (`context`: the request by part, the tail, compaction, `state.md`,
//!   the files in view), Model (`model`) and Tools (`tools`).
//!   `primitives`: their reads (the
//!   subject's replica, its effective definition, the five views) and the
//!   "Definition fields" table.
//! - `moved`: the M4 tabs' old URLs, 301 to their pages (M9).
//! - `actions`: every `POST` of "Actions" (303 or the 409 page), mounted
//!   by the supervision feature; `forms`: their forms, for the pages;
//!   `post`: the operator and the form of one post.
//! - `GET /`: the Fleet page (`fleet_page`): the agents table in the status
//!   order, from `views` (supervision's view, the replica, `fleet.db`);
//!   below 700 px `phone`'s "Need attention" and "Working" lists.
//! - `GET /agents/<a>/events/<seq>`: one event of the log (`agent`).
//! - `GET /agents/<a>/children[/<c>[/events/<seq>]]`: the agent's
//!   children, a child's log page and one of its events (`children`).
//! - `GET /inbox`, `/alerts`, `/events`, `/definitions`: the fleet's
//!   lists (`lists`). `charts`: the chart rows of `/`, `/alerts`,
//!   `/inbox` and `/events`, with their range line (`?days=`).
//! - `GET /releases`: the builds the fleet runs and every release of the
//!   repository's `CHANGELOG.md`, which is built into fleetd (`releases`).
//! - `alerts`: how the Fleet, Alerts and agent pages show an alert (one
//!   line, the full text behind `<details>`).
//! - `GET /static/daffy.css`: the one stylesheet, built into the binary.
//!   `features::auth` lets every person read it, so the 401 and 403 pages
//!   have it too.
//! - `GET /theme?set=<dark|light>&back=<path>`: sets the `theme` cookie
//!   (1 year, `SameSite=Strict`) and answers 303 to `back`. The cookie is
//!   the browser's: no fleet state changes. Open to every person, like the
//!   stylesheet: the 401 and 403 pages have the link.
//! - `definition`: the Harness page, `/agents/<a>/harness`: `harness`'s
//!   parts (runtime, loop, hooks, plug-ins, fields) and the definition
//!   editor (its posts under `/agents/<a>/definition`). The definitions
//!   feature mounts it (a save wakes its sync long-polls).
//! - `live`: each page's stream (`<path>/stream`, SSE patches) and
//!   `GET /static/dash.js`, the one script, open to every person like the
//!   stylesheet.
//! - `inbox`: the dashboard channel, `GET /agents/<a>/trigger` (transcript,
//!   send box) and `POST /agents/<a>/send`; `trigger`: that page's own
//!   parts ("Woke on", timers, channels, the Trigger fields).
//! - `files`: `GET /agents/<a>/context/files?path=<p>`, through
//!   `daffy-exe-api`.
//! - `tools`: `GET /tools`, the gateway's backends and catalog, the
//!   agent's Tools page (an `AgentPage`), and their actions.
//! - `procs`: the procedures' actions (Run), mounted by `proc_runner`.
//! - `chat`: the `/chat/*` pages (DM and room lists, a DM, a room, a
//!   thread, redaction) and their streams, from `fleetd/chat.md`; the
//!   site bar's `Chat (n)` is the operator's unread messages.
//! - [`not_found`]: the 404 page of every other dashboard path, with the
//!   list of agents (port 8000's fallback).
//!
//! No table: the dashboard keeps no data of its own (`alert_acks` is
//! supervision's).
//!
//! Work a request hands on keeps its [`ui::limits`]: a thread through
//! [`blocking`], a task through `ui::limits::spawn`. The raw calls
//! (`crate::blocking`, `tokio::spawn`, `spawn_blocking`, a thread) are
//! `clippy::disallowed_methods` here (`clippy.toml`), so a page cannot
//! fall back to the default limits by mistake.
#![deny(clippy::disallowed_methods)]

pub(crate) mod actions;
mod agent;
mod alerts;
mod charts;
mod chat;
mod child;
mod children;
mod context;
pub(crate) mod definition;
mod feedback;
mod files;
mod fleet_page;
mod forms;
mod harness;
mod heads;
mod inbox;
mod inbox_parts;
mod lists;
mod live;
mod model;
mod moved;
mod overview;
pub(crate) mod page;
mod pages;
mod phone;
mod post;
mod primitives;
pub(crate) mod procs;
mod releases;
mod tools;
mod trigger;
mod ui;
mod views;
mod who;

use axum::Router;
use axum::extract::{Query, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, LOCATION, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::auth::User;
use daffy_core::fleet::dashboard;
use daffy_core::fleet::{FleetError, Schema, supervision};
use serde::Deserialize;

use self::page::{Head, Nav, Theme, html};
use crate::fleet::error_body;
use crate::html::escape;
use crate::{Feature, Fleet, Parts, no_recover};

pub const FEATURE: Feature = Feature {
    schema: Schema { feature: "dashboard", migrations: &[] },
    recover: no_recover,
    mount,
};

/// `/static/daffy.css` (`fleetd/dashboard.md`, "Theme and layout").
const STYLESHEET: &str = include_str!("daffy.css");

/// The `Set-Cookie` of `theme`: one year, this site only.
fn theme_cookie(theme: Theme) -> HeaderValue {
    HeaderValue::from_static(match theme {
        Theme::Dark => "theme=dark; Path=/; Max-Age=31536000; SameSite=Strict",
        Theme::Light => "theme=light; Path=/; Max-Age=31536000; SameSite=Strict",
    })
}

#[derive(Clone)]
pub(crate) struct Dash {
    fleet: Fleet,
}

fn mount(fleet: &Fleet) -> Parts {
    let d = Dash { fleet: fleet.clone() };
    let routes = Router::new()
        .route("/", get(fleet_page::fleet_page))
        .route("/agents/{agent}/events/{seq}", get(agent::event_page))
        .route("/inbox", get(lists::inbox_page))
        .route("/alerts", get(lists::alerts_page))
        .route("/events", get(lists::events_page))
        .route("/definitions", get(lists::definitions_page))
        .route("/releases", get(releases::page))
        .route(page::CSS, get(stylesheet))
        .route("/theme", get(theme))
        .merge(pages::routes())
        .merge(moved::routes())
        .merge(inbox::routes())
        .merge(chat::routes())
        .merge(feedback::routes())
        .merge(live::routes())
        .merge(tools::routes())
        .merge(children::routes())
        .with_state(d)
        .merge(files::routes(fleet));
    Parts::new().dashboard(routes)
}

/// [`crate::blocking`] with the request's [`ui::limits`]: a page that
/// renders on that thread clamps by the fleet's settings. Every dashboard
/// module goes through this one.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ErrorBody> + Send + 'static,
) -> Result<T, ErrorBody> {
    #[expect(clippy::disallowed_methods, reason = "the one call, with the limits carried")]
    crate::blocking(ui::limits::carry(f)).await
}

/// The layer on every dashboard route (`http::private`): the request runs
/// with the fleet's `dashboard.clamp_lines` and `dashboard.json_collapse`,
/// and with the operator's permission to write (`fleetd/auth.md`,
/// "Writes"): a read-only operator's pages draw no action form.
pub(crate) async fn limits(State(fleet): State<Fleet>, req: Request, next: Next) -> Response {
    let read_only = req.extensions().get::<User>().is_some_and(|u| u.read_only);
    let limits = ui::limits::Limits::of(fleet.settings()).read_only(read_only);
    ui::limits::scope(limits, next.run(req)).await
}

impl Dash {
    /// `f` on a connection of its own, off the async threads.
    async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> Result<T, FleetError> + Send + 'static,
    ) -> Result<T, ErrorBody> {
        let fleet = self.fleet.clone();
        blocking(move || {
            let db = fleet.reader().map_err(|e| error_body(&e))?;
            f(db.db()).map_err(|e| error_body(&e))
        })
        .await
    }

    /// The page `title` with `main` for `user`, in the frame with the menu.
    /// The counts are read here; if they cannot be, the menu shows `?`.
    async fn page(
        &self,
        user: &User,
        headers: &HeaderMap,
        path: &str,
        status: StatusCode,
        title: &str,
        main: &str,
    ) -> Response {
        let data = self.fleet.data().to_owned();
        let fleet = self.fleet.clone();
        let who = user.id.clone();
        // The menu's inbox and alert counts, and the operator's unread
        // chat messages; a read that fails leaves its badge out.
        let (counts, chat) = blocking(move || {
            let db = fleet.reader().map_err(|e| error_body(&e))?;
            let counts = dashboard::counts(db.db(), &data).ok();
            let chat = chat::unread_total(&db, &who).ok();
            Ok((counts, chat))
        })
        .await
        .unwrap_or((None, None));
        let head = Head {
            settings: self.fleet.settings(),
            now: self.fleet.clock().now(),
            theme: Theme::of(headers),
            user: Some(user),
        };
        let nav = Nav { path, counts, chat };
        html(status, page::render(&head, Some(&nav), title, main))
    }

    /// The 500 page: a read of `fleet.db` failed with `e`.
    async fn failed(
        &self,
        user: &User,
        headers: &HeaderMap,
        path: &str,
        e: &ErrorBody,
    ) -> Response {
        let main = format!("{}{}", ui::block::h1("Error"), error_box(e));
        let status = StatusCode::INTERNAL_SERVER_ERROR;
        self.page(user, headers, path, status, "Error", &main).await
    }
}

/// An error box, a notice (`ui::notice::error`): what failed, its code,
/// and what to do. Every refusal and failed read on a page is one of these.
fn error_box(e: &ErrorBody) -> String {
    ui::notice::error(e).into_string()
}

/// `line` in an alert notice.
fn alert_box(line: &ui::notice::Line) -> String {
    ui::notice::alert(None, line).into_string()
}

/// `/agents/<a>`: the agent page's path.
fn agent_href(agent: &str) -> String {
    format!("/agents/{}", escape(agent))
}

async fn stylesheet() -> Response {
    let css = HeaderValue::from_static("text/css; charset=utf-8");
    (StatusCode::OK, [(CONTENT_TYPE, css)], STYLESHEET).into_response()
}

#[derive(Deserialize)]
struct ThemeQuery {
    #[serde(default)]
    set: String,
    #[serde(default)]
    back: String,
}

/// `GET /theme`: the cookie, then back to the page. A `back` that is not a
/// path of this origin goes to `/`.
async fn theme(Query(q): Query<ThemeQuery>) -> Response {
    let theme = Theme::parse(&q.set);
    let local = q.back.starts_with('/') && !q.back.starts_with("//") && !q.back.contains('\\');
    let back = if local { HeaderValue::from_str(&q.back).ok() } else { None };
    let back = back.unwrap_or_else(|| HeaderValue::from_static("/"));
    let no_store = HeaderValue::from_static("no-store");
    (
        StatusCode::SEE_OTHER,
        [(LOCATION, back), (SET_COOKIE, theme_cookie(theme)), (CACHE_CONTROL, no_store)],
    )
        .into_response()
}

/// The 404 page of a dashboard path no route serves, for `user`: what was
/// not found, and every agent's name. `/agents/<a>…` of an agent not in
/// `agents` names the agent.
pub(crate) async fn not_found(
    fleet: &Fleet,
    user: &User,
    headers: &HeaderMap,
    uri: &Uri,
) -> Response {
    let d = Dash { fleet: fleet.clone() };
    let path = uri.path_and_query().map_or(uri.path(), |p| p.as_str());
    let agents = match d.read(supervision::agents).await {
        Ok(a) => a,
        Err(e) => return d.failed(user, headers, path, &e).await,
    };
    let agent =
        uri.path().strip_prefix("/agents/").map(|rest| rest.split('/').next().unwrap_or(""));
    let what = match agent {
        Some(a) if !agents.iter().any(|x| x == a) => format!("There is no agent {a}."),
        _ => format!("There is no page {}.", uri.path()),
    };
    let what = ui::notice::Line::new().text(&what);
    let mut main =
        format!("{}{}{}", ui::block::h1("Not found"), alert_box(&what), ui::block::h2("Agents"));
    if agents.is_empty() {
        let none = ui::notice::Line::new().text("No agents.");
        main.push_str(ui::notice::para(None, ui::notice::Look::Plain, &none).as_str());
    } else {
        let items = agents.iter().map(|a| ui::notice::Line::new().link(&agent_href(a), a));
        main.push_str(ui::block::list(Some("agent-list"), items).as_str());
    }
    d.page(user, headers, path, StatusCode::NOT_FOUND, "Not found", &main).await
}
