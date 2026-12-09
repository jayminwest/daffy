//! The procedures' pages and actions (`fleetd/dashboard.md`,
//! "Procedures (M10)"; `fleetd/procedures.md`, "Dashboard"). The reads and
//! the checks are `daffy_core::fleet::procedures`, as for `daffy proc`;
//! this module only renders and translates. The `proc_runner` feature
//! mounts [`routes`]: Run and Cancel go through its one trigger entry and
//! its VM removal.
//!
//! - `GET /procedures` (`list`): each procedure as `daffy proc ls`, with
//!   its next scheduled fire and 24 h cost, and the newest runs.
//! - `GET /procedures/<name>` (`editor`): the versioned editor, as the
//!   definition editor (Validate, Save, diff, Revert; the versions a page
//!   at a time, `?before=<version>`, `versions`), the
//!   triggers and meta, the caps with their form (`caps`), Enable,
//!   Disable, Delete and Run, with its posts under `/procedures/<name>/…`.
//! - `GET /procedures/<name>/runs` and `/runs/<id>` (`run`): the runs of
//!   a procedure; one run live: status, its journal, result, input and
//!   passes, and Cancel, Resume and Fork (`act`).
//! - `GET /runs/<id>/calls/c<n>-<k>` (`e<epoch>-c<n>-<k>` from epoch 2,
//!   the path's tail, [`call_href`]) (`call`): an agent call's log from
//!   its replica, read only, and its events; `…/context`, `…/model` and
//!   `…/tools`: the agent's pages for the call (`pages::CALL`).
//! - `POST /procedures/<name>/run {args?, back?}`: Run, a manual run by
//!   the operator's actor (`dashboard:<email>`), as `daffy proc run`.
//!   `args` is JSON text, default `{}`. 303 to `back`, else to the run's
//!   page; an unknown procedure the 404 page; a refusal 409.
//!
//! Each page's stream is its path plus `/stream` ([`Live`]). A procedure
//! may be named `stream`: `/procedures/stream` is the list's stream for
//! an `EventSource` (`Accept: text/event-stream`), else that procedure's
//! page.

mod act;
mod call;
mod caps;
mod editor;
mod lines;
mod list;
mod run;
mod tokens;
mod versions;

pub(super) use call::head as call_head;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::header::ACCEPT;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{get, post};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::procedures::{ProcedureError, manual_input};
use daffy_core::procedure::attribution::RunPath;
use serde_json::{Value, json};

use super::post::{Post, conflict, refused, see_other};
use super::ui::frame::{self, Part, TabLink, Title};
use super::ui::inline::Tone;
use super::ui::{self, Html};
use super::{Dash, error_box, live, not_found, pages};
use crate::Fleet;
use crate::features::auth::Operator;
use crate::features::proc_runner::start_run;
use crate::fleet::error_body;
use crate::html::escape;

/// The procedures' pages and action routes.
pub(crate) fn routes(fleet: &Fleet) -> Router {
    Router::new()
        .route("/procedures", get(list_page))
        .route("/procedures/stream", get(list_stream))
        .route("/procedures/{name}", get(procedure_page))
        .route("/procedures/{name}/stream", get(procedure_stream))
        .route("/procedures/{name}/runs", get(runs_page))
        .route("/procedures/{name}/runs/stream", get(runs_stream))
        .route("/procedures/{name}/run", post(run_now))
        .route("/runs/{run}", get(run_page))
        .route("/runs/{run}/stream", get(run_stream))
        .route("/runs/{run}/calls/{call}", get(call_page))
        .route("/runs/{run}/calls/{call}/stream", get(call_stream))
        .route("/runs/{run}/calls/{call}/events/{seq}", get(call::event_page))
        .merge(call_pages())
        .merge(editor::routes())
        .merge(act::routes())
        .merge(caps::routes())
        .with_state(Dash { fleet: fleet.clone() })
}

/// The agent's pages of a call (`pages::CALL`) under its log page, and
/// their streams.
fn call_pages() -> Router<Dash> {
    let mut r = Router::new();
    for page in pages::CALL {
        let at = format!("/runs/{{run}}/calls/{{call}}{}", page.tab.path());
        r = r
            .route(&at, get(move |d, op, h, uri, p, q| call::page(page, d, op, h, uri, p, q)))
            .route(
                &format!("{at}/stream"),
                get(
                    move |State(d): State<Dash>,
                          _: Operator,
                          h: HeaderMap,
                          Path((run, call)): Path<(String, String)>,
                          Query(q): Query<Vec<(String, String)>>| async move {
                        call::page_stream(page, &d, &h, (&run, &call), q)
                    },
                ),
            );
    }
    r
}

/// An answer body of a procedures error.
fn body(e: &ProcedureError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint())
}

/// A procedures page, as its stream renders it too.
#[derive(Clone)]
pub(super) enum Live {
    List,
    /// A procedure's page, its versions before the version given.
    Procedure(String, Option<u64>),
    Runs(String),
    Run(u64),
    /// A run and its call `c<n>-<k>`.
    Call(u64, String),
}

impl Live {
    /// The page's `<main>` from `db` (a reader); `None`: no such page.
    pub(super) fn main(&self, fleet: &Fleet, db: &FleetDb) -> Result<Option<String>, ErrorBody> {
        match self {
            Self::List => list::main(fleet, db).map(Some),
            Self::Procedure(name, before) => {
                let form = editor::Form { before: *before, ..editor::Form::default() };
                editor::main(fleet, db, name, &form)
            }
            Self::Runs(name) => run::runs_main(fleet, db, name),
            Self::Run(id) => run::main(fleet, db, *id),
            Self::Call(id, call) => call::main(fleet, *id, call, db),
        }
    }

    /// The ids its stream replaces.
    pub(super) fn parts(&self) -> &'static [&'static str] {
        match self {
            Self::List => &["proc-count", "procedures", "runs"],
            Self::Procedure(..) => &[
                "proc-summary",
                "proc-actions",
                "versions",
                "proc-triggers",
                "proc-tokens",
                "proc-caps",
                "proc-meta",
            ],
            Self::Runs(_) => &["runs"],
            Self::Run(_) => &[
                "run-error",
                "run-summary",
                "run-actions",
                "journal",
                "run-logs",
                "run-result",
                "passes",
            ],
            Self::Call(..) => &["call-summary", "log"],
        }
    }

    fn title(&self) -> String {
        match self {
            Self::List => "Procedures".into(),
            Self::Procedure(name, _) => format!("{name}: procedure"),
            Self::Runs(name) => format!("{name}: runs"),
            Self::Run(id) => format!("run {id}"),
            Self::Call(id, call) => format!("run {id}: {call}"),
        }
    }
}

/// The menu of a procedure's pages.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Editor,
    Runs,
    /// A run's page, and its calls'.
    Run,
}

/// The page of an agent call's try `p`: `/runs/<id>/calls/` and the
/// path's tail after `run-<id>/`; a script's path is its run's page.
pub(super) fn call_href(p: &RunPath) -> String {
    let run = p.run();
    let full = p.to_string();
    match full.split_once('/') {
        Some((_, tail)) => format!("/runs/{run}/calls/{tail}"),
        None => format!("/runs/{run}"),
    }
}

/// `/procedures/<name>`, escaped for an attribute.
fn href(name: &str) -> String {
    format!("/procedures/{}", escape(name))
}

/// A procedure's title line and tabs (Editor | Runs), with `tab` `cur`
/// (a run's page is under Runs): [`title`], then the tabs.
fn head(
    name: &str,
    description: &str,
    tab: Tab,
    run: Option<(&[(String, String)], &str)>,
) -> String {
    let base = href(name);
    let title = title(name, description, run);
    let shown = if tab == Tab::Run { Tab::Runs } else { tab };
    let tab = |t: Tab, label: &'static str, href: String| TabLink {
        label,
        href,
        cur: t == shown,
        badge: Html::default(),
    };
    let menu = frame::tabs(
        "proc-menu",
        &[tab(Tab::Editor, "Editor", base.clone()), tab(Tab::Runs, "Runs", format!("{base}/runs"))],
    );
    format!("{title}{menu}")
}

/// A procedure's title line: Fleet, Procedures, then the procedure and its
/// description; a run's page gives `run`, the pages under Runs and the
/// thing it shows, in place of the procedure as the name. A call's pages
/// have it over their own menu.
fn title(name: &str, description: &str, run: Option<(&[(String, String)], &str)>) -> String {
    let base = href(name);
    let mut crumbs = vec![("/procedures".to_owned(), "Procedures".to_owned())];
    let (title, role) = match run {
        Some((above, thing)) => {
            crumbs.push((base.clone(), name.to_owned()));
            crumbs.push((format!("{base}/runs"), "Runs".to_owned()));
            crumbs.extend_from_slice(above);
            (thing, None)
        }
        None => (name, Some(Part { id: None, text: description })),
    };
    frame::title(&Title { crumbs: &crumbs, name: title, status: None, role }).into_string()
}

/// A run's status in its tone.
fn status_cell(status: &str) -> Html {
    let t = match status {
        "succeeded" => Tone::Green,
        "failed" => Tone::Red,
        "queued" | "starting" | "running" => Tone::Amber,
        _ => Tone::Gray,
    };
    ui::inline::tone(status, t)
}

/// Whether a run of `status` has not ended: Cancel applies.
fn is_live(status: &str) -> bool {
    matches!(status, "queued" | "starting" | "running")
}

/// How long from `from` to `to`: `850ms`, `12.4s`, `3m 04s`, `2h 05m`.
fn took(from: daffy_core::Timestamp, to: daffy_core::Timestamp) -> String {
    let ms = u64::try_from(to.as_millis() - from.as_millis()).unwrap_or(0);
    match ms {
        0..1_000 => format!("{ms}ms"),
        1_000..60_000 => format!("{}.{}s", ms / 1000, ms % 1000 / 100),
        60_000..3_600_000 => format!("{}m {:02}s", ms / 60_000, ms / 1000 % 60),
        _ => format!("{}h {:02}m", ms / 3_600_000, ms / 60_000 % 60),
    }
}

/// `v` as a JSON view in a `div` of `id`.
fn json_div(id: &str, v: &Value) -> Html {
    ui::block::section(Some(id), ui::block::Show::All, &ui::json::view(v))
}

/// The page `live` for the operator: 200, the 404 page, or the 500 page.
async fn show(d: &Dash, op: Operator, headers: &HeaderMap, uri: &Uri, page: Live) -> Response {
    let Operator(user) = op;
    let path = uri.path_and_query().map_or(uri.path(), |p| p.as_str()).to_owned();
    let (fleet, p) = (d.fleet.clone(), page.clone());
    let main = crate::features::dashboard::blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        p.main(&fleet, &db)
    })
    .await;
    match main {
        Ok(Some(main)) => d.page(&user, headers, &path, StatusCode::OK, &page.title(), &main).await,
        Ok(None) => not_found(&d.fleet, &user, headers, uri).await,
        Err(e) => d.failed(&user, headers, &path, &e).await,
    }
}

/// Whether the request is an `EventSource`'s.
fn is_stream(headers: &HeaderMap) -> bool {
    headers
        .get_all(ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| v.contains("text/event-stream"))
}

async fn list_page(State(d): State<Dash>, op: Operator, h: HeaderMap, uri: Uri) -> Response {
    show(&d, op, &h, &uri, Live::List).await
}

async fn list_stream(State(d): State<Dash>, op: Operator, h: HeaderMap, uri: Uri) -> Response {
    if is_stream(&h) {
        return live::procs_stream(&d, Live::List);
    }
    show(&d, op, &h, &uri, Live::Procedure("stream".into(), super::definition::before(&uri))).await
}

async fn procedure_page(
    State(d): State<Dash>,
    op: Operator,
    h: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
) -> Response {
    let before = super::definition::before(&uri);
    show(&d, op, &h, &uri, Live::Procedure(name, before)).await
}

async fn procedure_stream(
    State(d): State<Dash>,
    _: Operator,
    uri: Uri,
    Path(name): Path<String>,
) -> Response {
    live::procs_stream(&d, Live::Procedure(name, super::definition::before(&uri)))
}

async fn runs_page(
    State(d): State<Dash>,
    op: Operator,
    h: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
) -> Response {
    show(&d, op, &h, &uri, Live::Runs(name)).await
}

async fn runs_stream(State(d): State<Dash>, _: Operator, Path(name): Path<String>) -> Response {
    live::procs_stream(&d, Live::Runs(name))
}

async fn run_page(
    State(d): State<Dash>,
    op: Operator,
    h: HeaderMap,
    uri: Uri,
    Path(run): Path<String>,
) -> Response {
    match run.parse() {
        Ok(id) => show(&d, op, &h, &uri, Live::Run(id)).await,
        Err(_) => not_found(&d.fleet, &op.0, &h, &uri).await,
    }
}

async fn run_stream(State(d): State<Dash>, _: Operator, Path(run): Path<u64>) -> Response {
    live::procs_stream(&d, Live::Run(run))
}

async fn call_page(
    State(d): State<Dash>,
    op: Operator,
    h: HeaderMap,
    uri: Uri,
    Path((run, call)): Path<(String, String)>,
) -> Response {
    match run.parse() {
        Ok(id) => show(&d, op, &h, &uri, Live::Call(id, call)).await,
        Err(_) => not_found(&d.fleet, &op.0, &h, &uri).await,
    }
}

async fn call_stream(
    State(d): State<Dash>,
    _: Operator,
    Path((run, call)): Path<(u64, String)>,
) -> Response {
    live::procs_stream(&d, Live::Call(run, call))
}

/// `POST /procedures/<name>/run`: Run.
async fn run_now(State(d): State<Dash>, Path(name): Path<String>, p: Post) -> Response {
    let actor = p.user.actor();
    let args = p.raw("args").trim().to_owned();
    let args: Result<Value, ErrorBody> = if args.is_empty() {
        Ok(json!({}))
    } else {
        serde_json::from_str(&args).map_err(|e| {
            let hint = Some(
                "Give a JSON value, for example {\"day\": \"2026-12-01\"}, or nothing.".into(),
            );
            ErrorBody::new("invalid", format!("args is not JSON: {e}"), hint)
        })
    };
    let done = match args {
        Ok(args) => {
            let input = manual_input(&actor, d.fleet.clock().now(), &args);
            start_run(&d.fleet, &name, "manual", actor, input, 0).await
        }
        Err(e) => Err(e),
    };
    let page = format!("/procedures/{name}");
    match done {
        Ok(run) => see_other(&p.back(format!("/runs/{run}"))),
        Err(e) if e.code == "not_found" => not_found(&d.fleet, &p.user, &p.headers, &p.uri).await,
        Err(e) => {
            let (back, boxes) = (p.back(page), error_box(&e));
            let main = refused(&name, &boxes, &back);
            conflict(&d, (&p.user, &p.headers), &back, &name, &boxes, Ok(main)).await
        }
    }
}
