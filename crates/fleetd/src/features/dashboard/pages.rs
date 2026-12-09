//! An agent's pages as data (`fleetd/dashboard.md`, "Primitive pages"):
//! each page module declares one [`AgentPage`] (its tab, its render for a
//! [`Subject`] and the parts its stream patches) and is listed in [`ALL`];
//! this module mounts `GET /agents/<a><path>` and its stream
//! `<path>/stream` for each. A new page of an agent is thus one module and
//! one line here. A child's seven pages ([`CHILD`], "Child pages") are the
//! same type, rendered for the child's subject; `children` routes them.

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::get;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::dashboard::Subject;

use super::heads::Tab;
use super::{
    Dash, agent, child, context, live, model, moved, not_found, overview, primitives, tools,
};
use crate::Fleet;
use crate::features::auth::Operator;

/// The pages this module mounts.
const ALL: [&AgentPage; 5] =
    [&overview::PAGE, &agent::LOG, &context::PAGE, &model::PAGE, &tools::PAGE];

/// A child's pages, in the order of its menu: Context, Model and Tools are
/// the agent's; the others a child's own (`child`).
pub(super) const CHILD: [&AgentPage; 7] = [
    &child::OVERVIEW,
    &context::PAGE,
    &model::PAGE,
    &child::TRIGGER,
    &tools::PAGE,
    &child::HARNESS,
    &child::LOG,
];

/// A procedure run's agent call's pages beside its log (`procs`,
/// "Procedures (M10)"): the agent's, rendered for the call's subject.
pub(super) const CALL: [&AgentPage; 3] = [&context::PAGE, &model::PAGE, &tools::PAGE];

type Q = Query<Vec<(String, String)>>;

/// A page's query, as its pairs in order.
pub(super) type Pairs = [(String, String)];

/// The list a page's stream follows: new items go on top.
pub(super) struct Follows {
    /// The list's id, and the id prefix of its items.
    pub id: &'static str,
    pub prefix: &'static str,
    /// The items on one page; `None`: `dashboard.page_events`.
    pub page: Option<usize>,
}

/// A page's render: its `<main>` for a subject and a query, `None`
/// without the subject.
pub(super) type Main = fn(&Fleet, &FleetDb, &Subject, &Pairs) -> Result<Option<String>, ErrorBody>;

/// One of an agent's pages.
pub(super) struct AgentPage {
    pub tab: Tab,
    /// Its `<main>` for the subject (an agent in `agents`, or a child of
    /// one), from `db` (a reader) and its query: the page's own render,
    /// which the stream runs too. `None`: the agent has no such child.
    pub main: Main,
    /// The ids its stream replaces; the menus' are added.
    pub parts: &'static [&'static str],
    /// Its Control fieldset (`controls-<a>`) is a part too.
    pub controls: bool,
    /// The list its stream follows, unless the page is paged back
    /// (`before`).
    pub follow: Option<Follows>,
}

impl AgentPage {
    /// The page's title: the subject's name, then the page's.
    pub(super) fn title(&self, name: &str) -> String {
        match self.tab {
            Tab::Overview => name.to_owned(),
            tab => format!("{name}: {}", tab.title().to_ascii_lowercase()),
        }
    }
}

/// The routes of every page of [`ALL`] and of their streams.
pub(super) fn routes() -> Router<Dash> {
    let mut r = Router::new();
    for page in ALL {
        let at = format!("/agents/{{agent}}{}", page.tab.path());
        r = r
            .route(
                &at,
                get(
                    move |d: State<Dash>,
                          op: Operator,
                          h: HeaderMap,
                          uri: Uri,
                          a: Path<String>,
                          q: Q| { show(page, d, op, h, uri, a, q) },
                ),
            )
            .route(
                &format!("{at}/stream"),
                get(
                    move |d: State<Dash>,
                          op: Operator,
                          h: HeaderMap,
                          uri: Uri,
                          a: Path<String>,
                          q: Q| {
                        live::page_stream(page, d, op, h, uri, a, q)
                    },
                ),
            );
    }
    r
}

/// `GET` of `page`; the Overview with a log query is the log's old URL.
async fn show(
    page: &'static AgentPage,
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(agent): Path<String>,
    Query(q): Q,
) -> Response {
    if page.tab == Tab::Overview && moved::is_log_query(&q) {
        return moved::to(&uri, "", Tab::Log);
    }
    let path = uri.path_and_query().map_or(uri.path(), |p| p.as_str()).to_owned();
    let read = agent::known(&d.fleet, agent, move |fleet, db, name| {
        let main = (page.main)(fleet, db, &primitives::subject(name), &q)?;
        Ok(main.map(|m| (page.title(name.as_str()), m)))
    });
    match read.await {
        Ok(Some(Some((title, main)))) => {
            d.page(&user, &headers, &path, StatusCode::OK, &title, &main).await
        }
        Ok(_) => not_found(&d.fleet, &user, &headers, &uri).await,
        Err(e) => d.failed(&user, &headers, &path, &e).await,
    }
}
