//! The children pages (`fleetd/dashboard.md`, "Children", M7): each child
//! of an agent at every depth, from `supervision::children::list` (the
//! parent's replica, each child's own, and `model_calls` of the last 24 h).
//!
//! - `GET /agents/<a>/children`: one table, running children first, then
//!   the rest newest first; a subagent's subsessions under it (artboard
//!   `Children`).
//! - `GET /agents/<a>/children/<c><page>`: one of the child's seven pages
//!   (`pages::CHILD`, "Child pages"): `<page>` is empty (Overview),
//!   `/context`, `/model`, `/trigger`, `/tools`, `/harness` or `/log`;
//!   `/context/files` is its files page. `<c>` is `<name>`,
//!   `sub-<step_id>` or `<name>/sub-<step_id>`. The Overview with
//!   `before` is the log's old URL: 301 to `/log`.
//! - `GET /agents/<a>/children/<c>/events/<seq>`: one event of it.
//! - Each page's `<path>/stream` (`live`).
//!
//! No form: the operator reaches a child through its parent (A14). A child
//! the list does not have, like an agent not in `agents`, is the 404 page.

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::get;
use daffy_core::children::ChildPath;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::dashboard::Subject;
use daffy_core::fleet::supervision::children::{self, Child};
use daffy_core::fleet::{AgentName, FleetDb};
use daffy_core::replica::read;
use daffy_core::timefmt::{self, Zone};
use daffy_core::{Seq, Timestamp, replica};

use super::agent::{self, known};
use super::fleet_page::cost_cell;
use super::heads::{self, Tab};
use super::pages::{self, AgentPage, Pairs};
use super::ui::block::{Show, section};
use super::ui::inline::Tone;
use super::ui::notice::{Line, Look, para};
use super::ui::table::{Row, RowState, Table};
use super::ui::{self, Html, Kind, Value, inline};
use super::{Dash, charts, child, files, live, moved, not_found, views, who};
use crate::Fleet;
use crate::features::auth::Operator;

/// The routes of this module, for the dashboard's router.
pub(super) fn routes() -> Router<Dash> {
    Router::new()
        .route("/agents/{agent}/children", get(children_page))
        .route("/agents/{agent}/children/{*rest}", get(child_route))
}

/// What a path under `/agents/<a>/children/` asks for.
#[derive(Clone)]
pub(super) enum Target {
    /// One of the child's pages of `pages::CHILD`.
    Page(ChildPath, &'static AgentPage),
    Event(ChildPath, Seq),
    /// Its files page.
    Files(ChildPath),
}

/// The page of `pages::CHILD` at `tail`, the path after `<c>`.
fn page_at(tail: &str) -> Option<&'static AgentPage> {
    pages::CHILD.into_iter().find(|p| p.tab.path() == tail)
}

/// `rest` of `/agents/<agent>/children/<rest>`: a stream (`Some(None)`
/// for the children page's own), else the page; `None` for a path that
/// names no child of `agent`. A segment `sub-<n>` is a child's: a
/// subagent's subsession, not a page.
fn parse(agent: &AgentName, rest: &str) -> Option<(Option<Target>, bool)> {
    if rest == "stream" {
        return Some((None, true));
    }
    let (rest, stream) = rest.strip_suffix("/stream").map_or((rest, false), |r| (r, true));
    if let Some((child, seq)) = rest.rsplit_once("/events/") {
        let path = child_path(agent, child)?;
        return Some((Some(Target::Event(path, Seq(seq.parse().ok()?))), stream));
    }
    let (child, tail) = match rest.split_once('/') {
        Some((first, more)) if more.starts_with("sub-") => match more.split_once('/') {
            Some((sub, tail)) => (rest.get(..first.len() + 1 + sub.len())?, format!("/{tail}")),
            None => (rest, String::new()),
        },
        Some((first, tail)) => (first, format!("/{tail}")),
        None => (rest, String::new()),
    };
    let path = child_path(agent, child)?;
    let target = if tail == Tab::Files.path() {
        Target::Files(path)
    } else {
        Target::Page(path, page_at(&tail)?)
    };
    Some((Some(target), stream))
}

/// `<agent>/<child>`, a child (never the agent itself).
fn child_path(agent: &AgentName, child: &str) -> Option<ChildPath> {
    let path = ChildPath::parse(&format!("{agent}/{child}")).ok()?;
    path.parent()?;
    Some(path)
}

/// A `lost` or `failed` child's row is red.
fn bad(c: &Child) -> bool {
    matches!(c.status.as_str(), "lost" | "failed")
}

/// A time value: how long ago, the full time as its title; absent with
/// no time.
pub(super) fn when_value(t: Option<Timestamp>, now: Timestamp) -> Value {
    t.map(|t| inline::titled(&timefmt::relative(t, now), &timefmt::absolute(t, &Zone::utc())))
        .into()
}

/// The table (`children`): one row per child, a subagent's subsessions
/// under it. On a phone: Child, Status, Started and Steps.
fn table(rows: &[Child], now: Timestamp) -> String {
    let body = if rows.is_empty() { ui::empty(None, "No children.") } else { listed(rows, now) };
    section(Some("children"), Show::All, &body).into_string()
}

/// A child's status in capitals, in its color: running blue, done green,
/// ended amber (it stopped before `done`), failed and lost red.
fn status(c: &Child) -> Html {
    let tone = match c.status.as_str() {
        "running" | "working" => Tone::Blue,
        "done" => Tone::Green,
        "ended" => Tone::Amber,
        "failed" | "lost" => Tone::Red,
        _ => return Html::text(&c.status.to_uppercase()),
    };
    inline::tone(&c.status.to_uppercase(), tone)
}

/// How long a child ran: from its start to its end, or to `now` while it
/// runs; the end in its title.
fn duration(c: &Child, now: Timestamp) -> Html {
    let end = c.ended_at.unwrap_or(now);
    let ran = timefmt::span(end.saturating_since(c.started_at));
    match c.ended_at {
        Some(t) => inline::titled(&ran, &format!("ended {}", timefmt::absolute(t, &Zone::utc()))),
        None => Html::text(&ran),
    }
}

/// The directory every worktree is under, with its `/`: what the
/// Worktree column leaves out. None for fewer than two worktrees.
fn worktree_base(rows: &[Child]) -> Option<String> {
    let mut trees = rows.iter().filter_map(|c| c.worktree.as_deref());
    let first = trees.next()?;
    let mut base = first.rfind('/').map(|i| &first[..=i])?;
    let mut n = 1;
    for t in trees {
        n += 1;
        while !t.starts_with(base) {
            base = base[..base.len() - 1].rfind('/').map(|i| &base[..=i])?;
        }
    }
    (n > 1 && base.len() > 1).then(|| base.to_owned())
}

/// The children's count line and their table.
fn listed(rows: &[Child], now: Timestamp) -> Html {
    let running = rows.iter().filter(|c| c.ended_at.is_none()).count();
    let base = worktree_base(rows);
    let mut count = Line::new().text(&format!("{} children, {running} running.", rows.len()));
    if let Some(b) = &base {
        count = count.text(" Worktrees under ").code(b).text(".");
    }
    let rows = rows.iter().map(|c| {
        let c_rel = who::rel(&c.path);
        // A subagent's subsession: under it, by its own segment.
        let (name, under) = match c_rel.split_once('/') {
            Some((_, sub)) => (sub.to_owned(), "\u{21b3} "),
            None => (c_rel.clone(), ""),
        };
        let href = who::base(&Subject::of(c.path.clone()));
        let tree = c
            .worktree
            .as_deref()
            .map(|t| base.as_deref().and_then(|b| t.strip_prefix(b)).unwrap_or(t).to_owned());
        Row::new()
            .state(bad(c).then_some(RowState::Bad))
            .cell(Html::text(under).then(&inline::link(&href, &name)))
            .cell(who::kind(c))
            .cell(status(c))
            .cell(c.model.as_deref())
            .cell(c.upstream.as_deref())
            .cell(when_value(Some(c.started_at), now))
            .cell(duration(c, now))
            .cell(c.steps.to_string())
            .cell(cost_cell(c.cost_micros, None))
            .cell(tree)
    });
    let table = Table::new(None)
        .col("Child", Kind::Ident)
        .wide_col("Kind", Kind::Status)
        .col("Status", Kind::Status)
        .wide_col("Model", Kind::Ident)
        .wide_col("Upstream", Kind::Ident)
        .col("Started", Kind::Time)
        .wide_col("Ran", Kind::Num)
        .col("Steps", Kind::Num)
        .wide_col("Cost", Kind::Num)
        .wide_col("Worktree", Kind::Code)
        .rows(rows);
    para(None, Look::Plain, &count).then(&table.render())
}

/// The children page's `<main>` from `db` (a reader). Its stream renders
/// it too.
pub(super) fn main(fleet: &Fleet, db: &FleetDb, agent: &AgentName) -> Result<String, ErrorBody> {
    let now = fleet.clock().now();
    let head = views::agent_head(fleet, agent)?;
    // The cost of each child's whole life: an ended one's 24 h is often 0.
    let rows = children::list(fleet.data(), db.db(), agent, None)
        .map_err(|e| crate::fleet::error_body(&e.into()))?;
    let mut main = heads::agent_head(
        agent.as_str(),
        &head,
        &views::agent_status(fleet, db, agent),
        Tab::Children,
    );
    main.push_str(charts::children::rows(&rows).as_str());
    main.push_str(&table(&rows, now));
    Ok(main)
}

/// The child event page's head and `<main>`; `None` without the child or
/// the event.
fn event_main(
    fleet: &Fleet,
    db: &FleetDb,
    path: &ChildPath,
    seq: Seq,
) -> Result<Option<String>, ErrorBody> {
    let Some((c, under)) = who::child(fleet, db, path)? else { return Ok(None) };
    let file = replica::file(fleet.data(), &path.to_string());
    let max = fleet.settings().file_max.0;
    let found = read::event(&file, seq, max).map_err(|e| child::replica_body(path, &e))?;
    let Some((event, blobs)) = found else { return Ok(None) };
    let mut main = who::child_head(fleet, &c, &under, Tab::Event(seq.get()))?;
    let s = Subject::of(path.clone());
    let (log, events) = (who::href(&s, Tab::Log), format!("{}/events", who::base(&s)));
    let (prev, next) = agent::EventNav::around(&file, seq);
    let nav = agent::EventNav { log: &log, events: &events, prev, next };
    main.push_str(&agent::event_body(&nav, &event, &blobs));
    Ok(Some(main))
}

/// `GET /agents/<a>/children`.
async fn children_page(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path(agent): Path<String>,
) -> Response {
    let read =
        known(&d.fleet, agent, |fleet, db, name| Ok((name.to_string(), main(fleet, db, name)?)));
    match read.await {
        Ok(Some((name, main))) => {
            let title = format!("{name} children");
            d.page(&user, &headers, uri.path(), StatusCode::OK, &title, &main).await
        }
        Ok(None) => not_found(&d.fleet, &user, &headers, &uri).await,
        Err(e) => d.failed(&user, &headers, uri.path(), &e).await,
    }
}

/// The page `target` asks for, its title and `<main>`; `None` without
/// the child (or the event). A files page's is empty: `files` renders it.
fn read_target(
    fleet: &Fleet,
    db: &FleetDb,
    name: &AgentName,
    target: Option<&Target>,
    q: &Pairs,
) -> Result<Option<(String, String)>, ErrorBody> {
    Ok(match target {
        None => Some((format!("{name} children"), main(fleet, db, name)?)),
        Some(Target::Page(child, page)) => {
            let s = Subject::of(child.clone());
            (page.main)(fleet, db, &s, q)?.map(|m| (page.title(&child.to_string()), m))
        }
        Some(Target::Event(child, seq)) => {
            event_main(fleet, db, child, *seq)?.map(|m| (format!("{child} event {seq}"), m))
        }
        Some(Target::Files(child)) => who::child(fleet, db, child)?.map(|_| Default::default()),
    })
}

/// `GET /agents/<a>/children/<rest>`: a child's page, one of its events,
/// or the stream of one of the children pages.
async fn child_route(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path((agent, rest)): Path<(String, String)>,
    Query(q): Query<Vec<(String, String)>>,
) -> Response {
    let path = uri.path_and_query().map_or(uri.path(), |p| p.as_str()).to_owned();
    let parsed = AgentName::parse(&agent).ok().and_then(|a| Some((parse(&a, &rest)?, a)));
    let Some(((target, stream), name)) = parsed else {
        return not_found(&d.fleet, &user, &headers, &uri).await;
    };
    // The child's log page was its bare path, paged by `before`.
    if let (Some(Target::Page(_, page)), false) = (&target, stream)
        && page.tab == Tab::Overview
        && moved::is_log_query(&q)
    {
        return moved::to(&uri, "", Tab::Log);
    }
    let (wanted, query) = (target.clone(), q.clone());
    let read = known(&d.fleet, agent, move |fleet, db, name| {
        read_target(fleet, db, name, wanted.as_ref(), &query)
    });
    let (title, main) = match read.await {
        Ok(Some(Some(found))) => found,
        Ok(_) => return not_found(&d.fleet, &user, &headers, &uri).await,
        Err(e) => return d.failed(&user, &headers, &path, &e).await,
    };
    if stream {
        return live::children_stream(&d, &headers, q, name, target);
    }
    if let Some(Target::Files(child)) = target {
        let exe = files::ExeApi::new(&d.fleet.settings().exe_api_url);
        let at = q.iter().find(|(k, _)| k == "path").map_or("", |(_, v)| v.as_str());
        let s = Subject::of(child);
        return files::show(&d, &exe, (&user, &headers, &uri), s, at).await;
    }
    d.page(&user, &headers, &path, StatusCode::OK, &title, &main).await
}
