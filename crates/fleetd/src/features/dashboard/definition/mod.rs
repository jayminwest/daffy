//! The Harness page and its definition editor (`fleetd/dashboard.md`,
//! "Harness page", "Actions"): the page `/agents/<a>/harness` (M9; its
//! old path `/definition` answers 301) and the editor's three posts, which
//! keep their paths. The checks and the rows are
//! `daffy_core::fleet::definitions`, as for `daffy def`; this module only
//! renders and translates.
//!
//! - `GET`: the page of artboard `Harness` (`view`): the runtime, loop,
//!   hooks and plug-ins (`harness`) above the editor, as artboard
//!   `Definition` has it: a note of the running and latest versions; the
//!   latest text in the editor, with `base` = its version, and the diff
//!   from the running version to the latest; under them the versions,
//!   newest first, `dashboard.page_rows` a page (`?before=<version>`
//!   pages back), each older one with a revert button; beside them the
//!   other agents' running and latest versions, and the "Definition
//!   fields" of Harness.
//! - `POST …/definition/validate {text, comment, base}`: the save checks
//!   with no row (`definitions::validate`). 200: the page with the text
//!   kept and the result.
//! - `POST …/definition {text, comment, base}`: `definitions::save_on` by
//!   the operator's actor (`saved_by` `dashboard:<email>`). 303 to the
//!   page. 409 with the text kept and an error box when a check fails or
//!   `base` is not the latest; then also the diff from `base` to the
//!   latest, and `base` is the latest, so a save after the merge goes in.
//! - `POST …/definition/revert {version}`: `definitions::revert_by`. 303;
//!   409 for a version the agent does not have.
//!
//! A browser sends a textarea's lines with CRLF: the text is saved with LF.
//! The definitions feature mounts these routes, so that a save wakes its
//! sync long-polls (`saved`) and the agent gets the version at once.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::header::LOCATION;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use daffy_core::Timestamp;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::auth::User;
use daffy_core::fleet::dashboard::charts::Range;
use daffy_core::fleet::dashboard::{self, AgentHead};
use daffy_core::fleet::definitions::{self as defs, DefError, Saved, Version, VersionMeta};
use daffy_core::fleet::supervision as sup;
use daffy_core::fleet::supervision::Status;
use daffy_core::fleet::{AgentName, FleetDb};
use daffy_core::replica;
use tokio::sync::Notify;

use super::post::Post;
use super::ui;
use super::{Dash, not_found};
use crate::features::auth::Operator;
use crate::features::dashboard::blocking;
use crate::fleet::error_body;
use crate::{BINARY, Fleet};

mod view;

pub(super) use view::{refusal, render};

/// The editor's routes on `fleet`; `saved` wakes the sync long-polls.
pub(crate) fn routes(fleet: &Fleet, saved: Arc<Notify>) -> Router {
    let e = Editor { dash: Dash { fleet: fleet.clone() }, saved };
    Router::new()
        .route("/agents/{agent}/harness", get(show))
        .route("/agents/{agent}/definition", get(super::moved::to_harness).post(save))
        .route("/agents/{agent}/definition/validate", post(validate))
        .route("/agents/{agent}/definition/revert", post(revert))
        .with_state(e)
}

#[derive(Clone)]
struct Editor {
    dash: Dash,
    saved: Arc<Notify>,
}

/// The editor form.
struct Edit {
    text: String,
    comment: String,
    /// The version the text was made from. None sent (or not a number):
    /// 0, never the latest.
    base: u64,
}

impl Edit {
    /// The editor form of post `p`.
    fn of(p: &Post) -> Self {
        let (text, comment) = (p.raw("text").to_owned(), p.raw("comment").to_owned());
        Self { text, comment, base: p.number("base") }
    }

    /// The text as the operator wrote it: LF line ends.
    fn text(&self) -> String {
        self.text.replace("\r\n", "\n")
    }
}

/// What the editor holds: the operator's text after a post, else the latest.
pub(super) struct Draft {
    text: String,
    comment: String,
    /// `None`: the latest version.
    base: Option<u64>,
}

/// The box above the editor.
pub(super) enum Note {
    None,
    /// Validate passed: the version a save adds, `None` when it adds none.
    Valid(Option<u64>),
    Refused(ErrorBody),
}

/// What the page reads.
pub(super) struct Sources {
    latest: Version,
    /// Oldest first.
    versions: Vec<VersionMeta>,
    /// The page of versions shown: those before this one; `None`: the
    /// newest.
    before: Option<u64>,
    /// The versions a page (`dashboard.page_rows`).
    rows: usize,
    /// The heading and sub-menu of the agent's pages, with the `version`
    /// of the last `definition_loaded` in the replica.
    head: AgentHead,
    /// The agent's status, for the title line.
    status: Status,
    /// The agent last started with a binary older than this fleetd.
    warning: Option<String>,
    /// From which version, the changed fields and the line diff.
    diff: Option<(u64, Vec<String>, String)>,
    /// Every other agent, by name.
    others: Vec<Other>,
    /// The Harness page's parts (`harness`): its charts, above the
    /// editor, and under the other agents.
    harness: (String, ui::Html, ui::Html),
    now: Timestamp,
}

/// Another agent's row of the "Other agents" table.
struct Other {
    agent: AgentName,
    running: Option<u64>,
    latest: VersionMeta,
}

/// The sources of `agent`'s page, with the diff to the latest from
/// `from`, else from the running version, the versions before `before`
/// and the charts over `range`.
pub(super) fn sources(
    fleet: &Fleet,
    agent: &AgentName,
    from: Option<u64>,
    (before, range): (Option<u64>, Range),
) -> Result<Sources, DefError> {
    let db = fleet.reader()?;
    let latest = defs::latest(db.db(), agent)?;
    let versions = defs::list(db.db(), agent)?;
    let file = replica::file(fleet.data(), agent.as_str());
    let head = dashboard::agent_head(fleet.data(), agent).unwrap_or_default();
    let running = head.running;
    let binary = replica::binary(&file).ok().flatten();
    let warning = binary.and_then(|b| defs::older_binary(agent.as_str(), &b, BINARY));
    let from = from.or(running).filter(|v| *v != latest.meta.version);
    let old = from.and_then(|v| defs::get(db.db(), agent, v).ok());
    let diff = old.map(|old| {
        let fields = defs::changed_fields(&old.text, &latest.text);
        (old.meta.version, fields, defs::line_diff(&old.text, &latest.text))
    });
    let others = others(fleet, &db, agent)?;
    let harness = super::harness::parts(fleet, &db, agent, range);
    let now = fleet.clock().now();
    let status = super::views::agent_status(fleet, &db, agent);
    let rows = super::ui::page_rows(fleet.settings()) as usize;
    Ok(Sources {
        latest,
        versions,
        before,
        rows,
        head,
        status,
        warning,
        diff,
        others,
        harness,
        now,
    })
}

/// The agents but `agent`, with their running and latest versions, as on
/// `/definitions`.
fn others(fleet: &Fleet, db: &FleetDb, agent: &AgentName) -> Result<Vec<Other>, DefError> {
    let mut out = Vec::new();
    for name in sup::agents(db.db())? {
        let Ok(other) = AgentName::parse(&name) else { continue };
        if other == *agent {
            continue;
        }
        let latest = defs::latest(db.db(), &other)?.meta;
        let running = replica::running(&replica::file(fleet.data(), &name)).ok().flatten();
        out.push(Other { agent: other, running, latest });
    }
    Ok(out)
}

pub(super) fn body(e: &DefError) -> ErrorBody {
    ErrorBody::new(e.code(), e.to_string(), e.hint())
}

/// The page of versions `uri` asks for: its `before`.
pub(super) fn before(uri: &Uri) -> Option<u64> {
    let query = uri.query()?;
    query.split('&').find_map(|kv| kv.strip_prefix("before=")?.parse().ok())
}

/// The charts' range `uri` asks for: its `days`.
fn range(uri: &Uri) -> Range {
    Range::parse(uri.query().and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("days="))))
}

/// `/agents/<a>/harness`.
fn page_path(agent: &str) -> String {
    super::heads::href(agent, super::heads::Tab::Harness)
}

/// `/agents/<a>/definition`: where the editor's forms post.
fn post_path(agent: &str) -> String {
    format!("{}/definition", super::heads::href(agent, super::heads::Tab::Overview))
}

/// 303 to the editor page.
fn back(agent: &AgentName) -> Response {
    let to = HeaderValue::from_str(&page_path(agent.as_str()))
        .unwrap_or_else(|_| HeaderValue::from_static("/"));
    (StatusCode::SEE_OTHER, [(LOCATION, to)]).into_response()
}

/// A request's parts every answer needs.
struct Req {
    user: User,
    headers: HeaderMap,
    uri: Uri,
}

impl From<Post> for Req {
    fn from(p: Post) -> Self {
        let Post { user, headers, uri, .. } = p;
        Self { user, headers, uri }
    }
}

impl Editor {
    /// Runs `f` on the one writer, off the async threads.
    async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut daffy_core::fleet::FleetDb) -> Result<T, DefError> + Send + 'static,
    ) -> Result<Result<T, DefError>, ErrorBody> {
        let fleet = self.dash.fleet.clone();
        blocking(move || fleet.write(|db| Ok(f(db))).map_err(|e| error_body(&e))).await
    }

    /// Wakes the long-polls when `saved` added a row.
    fn wake(&self, saved: &Saved) {
        if saved.added {
            self.saved.notify_waiters();
        }
    }

    /// The page of `agent` with `status`: `draft` in the editor (else the
    /// latest), `note` above it, the diff from `from` (else the running
    /// version). 404 for an agent not in `agents`.
    async fn page(
        &self,
        r: &Req,
        agent: &str,
        status: StatusCode,
        draft: Option<Draft>,
        note: Note,
        from: Option<u64>,
    ) -> Response {
        let Ok(name) = AgentName::parse(agent) else {
            return not_found(&self.dash.fleet, &r.user, &r.headers, &r.uri).await;
        };
        let fleet = self.dash.fleet.clone();
        let paged = (before(&r.uri), range(&r.uri));
        let read = blocking(move || Ok(sources(&fleet, &name, from, paged))).await;
        let path = page_path(agent);
        let s = match read {
            Ok(Ok(s)) => s,
            Ok(Err(DefError::NoAgent { .. })) => {
                return not_found(&self.dash.fleet, &r.user, &r.headers, &r.uri).await;
            }
            Ok(Err(e)) => return self.dash.failed(&r.user, &r.headers, &path, &body(&e)).await,
            Err(e) => return self.dash.failed(&r.user, &r.headers, &path, &e).await,
        };
        let main = render(agent, &s, draft, &note);
        let title = format!("{agent}: harness");
        self.dash.page(&r.user, &r.headers, &path, status, &title, &main).await
    }
}

/// `GET /agents/<a>/harness`.
async fn show(
    State(e): State<Editor>,
    Operator(user): Operator,
    Path(agent): Path<String>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let r = Req { user, headers, uri };
    e.page(&r, &agent, StatusCode::OK, None, Note::None, None).await
}

/// `POST /agents/<a>/definition/validate`: the checks, no row.
async fn validate(State(e): State<Editor>, Path(agent): Path<String>, post: Post) -> Response {
    let f = Edit::of(&post);
    let r = Req::from(post);
    let text = f.text();
    let draft = Draft { text: text.clone(), comment: f.comment, base: Some(f.base) };
    let Ok(name) = AgentName::parse(&agent) else {
        return not_found(&e.dash.fleet, &r.user, &r.headers, &r.uri).await;
    };
    let fleet = e.dash.fleet.clone();
    let checked = blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        Ok(defs::validate(db.db(), &name, &text))
    })
    .await;
    let note = match checked {
        Ok(Ok(n)) => Note::Valid(n),
        // The page answers 404 for it.
        Ok(Err(DefError::NoAgent { .. })) => Note::None,
        Ok(Err(e)) => Note::Refused(body(&e)),
        Err(e) => Note::Refused(e),
    };
    e.page(&r, &agent, StatusCode::OK, Some(draft), note, None).await
}

/// `POST /agents/<a>/definition`: save as the next version.
async fn save(State(e): State<Editor>, Path(agent): Path<String>, post: Post) -> Response {
    let f = Edit::of(&post);
    let r = Req::from(post);
    let Ok(name) = AgentName::parse(&agent) else {
        return not_found(&e.dash.fleet, &r.user, &r.headers, &r.uri).await;
    };
    let (text, by, base) = (f.text(), r.user.actor(), f.base);
    let comment = f.comment.clone();
    let who = name.clone();
    let saved = e.write(move |db| defs::save_on(db, &who, base, &text, &by, &comment)).await;
    let mut draft = Draft { text: f.text(), comment: f.comment, base: Some(base) };
    let (note, from) = match saved {
        Ok(Ok(saved)) => {
            e.wake(&saved);
            return back(&name);
        }
        Ok(Err(stale @ DefError::Stale { base, .. })) => {
            draft.base = None;
            (Note::Refused(body(&stale)), Some(base))
        }
        Ok(Err(DefError::NoAgent { .. })) => {
            return not_found(&e.dash.fleet, &r.user, &r.headers, &r.uri).await;
        }
        Ok(Err(e)) => (Note::Refused(body(&e)), None),
        Err(e) => (Note::Refused(e), None),
    };
    e.page(&r, &agent, StatusCode::CONFLICT, Some(draft), note, from).await
}

/// `POST /agents/<a>/definition/revert`: an old text as the next version.
async fn revert(State(e): State<Editor>, Path(agent): Path<String>, post: Post) -> Response {
    let version = post.number("version");
    let r = Req::from(post);
    let Ok(name) = AgentName::parse(&agent) else {
        return not_found(&e.dash.fleet, &r.user, &r.headers, &r.uri).await;
    };
    let (by, who) = (r.user.actor(), name.clone());
    let saved = e.write(move |db| defs::revert_by(db, &who, version, &by, "")).await;
    let note = match saved {
        Ok(Ok(saved)) => {
            e.wake(&saved);
            return back(&name);
        }
        Ok(Err(DefError::NoAgent { .. })) => {
            return not_found(&e.dash.fleet, &r.user, &r.headers, &r.uri).await;
        }
        Ok(Err(e)) => body(&e),
        Err(e) => e,
    };
    e.page(&r, &agent, StatusCode::CONFLICT, None, Note::Refused(note), None).await
}
