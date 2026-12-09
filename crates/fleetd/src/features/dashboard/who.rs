//! Whose pages (`fleetd/dashboard.md`, "Child pages"): an agent's, one
//! of its children's, or a procedure run's agent call's
//! ("Procedures (M10)"), as a [`Subject`]. The page modules render for a
//! subject through these: its paths ([`base`], [`href`]), its head
//! (an agent's or a child's, [`head`]), and the line a child page has in
//! place of each of the agent's forms ([`read_only`]). A child's pages
//! read its own replica (V3); their only links to the parent's pages are
//! the breadcrumb and these lines. A call's pages are under its log page
//! (`/runs/<id>/calls/<c>`), with the run's head and the call's menu
//! (`procs`), and have no files: its VM is gone.

use daffy_core::children::{ChildContext, ChildPath, Kind};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::dashboard::{self, AgentHead, Subject};
use daffy_core::fleet::supervision::children::{self, Child};
use daffy_core::fleet::{AgentName, FleetDb};
use daffy_core::{Timestamp, proxy, replica};

use super::heads::{self, Tab};
use super::ui::Html;
use super::ui::notice::{Line, Look, para};
use super::{procs, ui, views};
use crate::Fleet;
use crate::fleet::error_body;

/// `<c>` of `path`: the path under its agent.
pub(super) fn rel(path: &ChildPath) -> String {
    let p = path.to_string();
    let root = path.root().as_str().len() + 1;
    p.get(root..).unwrap_or_default().to_owned()
}

/// The path of `s`'s Overview, escaped: `/agents/<a>` or
/// `/agents/<a>/children/<c>`; a call's log page, `/runs/<id>/calls/<c>`.
/// Every page of it is under it.
pub(super) fn base(s: &Subject) -> String {
    if let Some(p) = s.run_call() {
        return procs::call_href(&p);
    }
    match &s.child {
        Some(c) => heads::child_href(s.agent.as_str(), &rel(c)),
        None => heads::href(s.agent.as_str(), Tab::Overview),
    }
}

/// The path of `s`'s page `tab`; a call's log is its base.
pub(super) fn href(s: &Subject, tab: Tab) -> String {
    match (s.run_call(), tab) {
        (Some(_), Tab::Log) => base(s),
        _ => format!("{}{}", base(s), tab.path()),
    }
}

/// Whether `s` has a files page: a call's VM is gone.
pub(super) fn has_files(s: &Subject) -> bool {
    s.run_call().is_none()
}

/// A link to `s`'s event `seq`, the seq as its text.
pub(super) fn event(s: &Subject, seq: impl std::fmt::Display) -> Html {
    ui::inline::link(&format!("{}/events/{seq}", base(s)), &seq.to_string())
}

/// The name a page shows: `pm`, `pm/lead`, `pm/sub-40`.
pub(super) fn name(s: &Subject) -> String {
    s.path().to_string()
}

/// The line in place of a form on a child's page (A14 as amended by V3):
/// `Read only: act through <a>.` with a link to the agent's page `tab`,
/// which has the form, then `what`. An agent's
/// page has the form: nothing. A call has no form anywhere: act on its
/// run's page.
pub(super) fn read_only(s: &Subject, tab: Tab, what: &str) -> Html {
    if let Some(p) = s.run_call() {
        let run = p.run();
        let line = Line::new()
            .text("Read only: an agent call has no form; act on ")
            .link(&format!("/runs/{run}"), &format!("run #{run}"))
            .text(".");
        return ui::notice::status(None, &line);
    }
    if s.child.is_none() {
        return Html::default();
    }
    let a = s.agent.as_str();
    let line = Line::new()
        .text("Read only: act through ")
        .link(&format!("/agents/{a}{}", tab.path()), a)
        .text(".")
        .text(&if what.is_empty() { String::new() } else { format!(" {what}") });
    para(None, Look::Hint, &line)
}

/// `agent`'s children, with the cost of the 24 h before `now`.
pub(super) fn list(
    fleet: &Fleet,
    db: &FleetDb,
    agent: &AgentName,
    now: Timestamp,
) -> Result<Vec<Child>, ErrorBody> {
    let since = Timestamp(now.as_millis() - proxy::DAY_MS);
    children::list(fleet.data(), db.db(), agent, Some(since)).map_err(|e| error_body(&e.into()))
}

/// The child `path`'s row of its agent's Children table, and the rows of
/// its children; `None` when the agent has no such child.
pub(super) fn child(
    fleet: &Fleet,
    db: &FleetDb,
    path: &ChildPath,
) -> Result<Option<(Child, Vec<Child>)>, ErrorBody> {
    let rows = list(fleet, db, path.root(), fleet.clock().now())?;
    let under: Vec<Child> =
        rows.iter().filter(|c| c.path.parent().as_ref() == Some(path)).cloned().collect();
    Ok(rows.into_iter().find(|c| c.path == *path).map(|c| (c, under)))
}

/// `subagent`, or `subsession, fork` / `subsession, fresh`.
pub(super) fn kind(c: &Child) -> String {
    match (c.kind, c.context) {
        // A child is never an agent; `list` gives none.
        (Kind::Subagent | Kind::Agent, _) => "subagent".into(),
        (Kind::Subsession, Some(ChildContext::Fresh)) => "subsession, fresh".into(),
        (Kind::Subsession, _) => "subsession, fork".into(),
    }
}

/// The start of `s`'s page `tab`: an agent's head, or a child's with its
/// own menu (its pending items, a subagent's running version and running
/// subsessions), or a call's (its run's head and the call's menu). A
/// child the agent does not have, a call not in its run's journal: `None`.
pub(super) fn head(
    fleet: &Fleet,
    db: &FleetDb,
    s: &Subject,
    tab: Tab,
) -> Result<Option<String>, ErrorBody> {
    if let Some(p) = s.run_call() {
        return procs::call_head(db, &p, tab);
    }
    let Some(path) = &s.child else {
        let head = views::agent_head(fleet, &s.agent)?;
        let status = views::agent_status(fleet, db, &s.agent);
        return Ok(Some(heads::agent_head(s.agent.as_str(), &head, &status, tab)));
    };
    let Some((c, under)) = child(fleet, db, path)? else { return Ok(None) };
    child_head(fleet, &c, &under, tab).map(Some)
}

/// The start of child `c`'s page `tab`, `under` its children's rows.
/// A child with no replica (a subsession stopped before its log was
/// whole) says so under it, on each of its pages.
pub(super) fn child_head(
    fleet: &Fleet,
    c: &Child,
    under: &[Child],
    tab: Tab,
) -> Result<String, ErrorBody> {
    let path = c.path.to_string();
    let file = replica::file(fleet.data(), &path);
    let body = |e: rusqlite::Error| views::replica_body(&path, &e.into());
    let head = AgentHead {
        running: match c.kind {
            Kind::Subsession => None,
            _ => replica::running(&file).map_err(|e| views::replica_body(&path, &e))?,
        },
        inbox: dashboard::inbox_pending(&file).map_err(body)?,
        children: under.iter().filter(|c| c.ended_at.is_none()).count() as u64,
        ..AgentHead::default()
    };
    let mut out =
        heads::child_head(c.path.root().as_str(), &rel(&c.path), &head, (&c.status, &kind(c)), tab);
    if !file.exists() {
        let line = Line::new().text("no log: it was stopped before its log was whole.");
        out.push_str(ui::notice::note(Some("no-log"), &line).as_str());
    }
    Ok(out)
}
