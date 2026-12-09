//! `/runs/<id>/calls/c<n>-<k>` (`e<epoch>-c<n>-<k>` from epoch 2, as
//! `RunPath`): try `k` of a run's agent call `n`, read only, from the log
//! its runner replicated (`replicas/<path>.db`).
//!
//! - The log page: the call's journal entry (of the try's epoch; an
//!   earlier epoch's names the current epoch's entry `n` beside it) and
//!   the log, newest first, each line linking to its event
//!   (`…/events/<seq>`).
//! - Context, Model and Tools (`pages::CALL`): the agent's pages, rendered
//!   for the call's subject (`Subject::call`) under the log page, as a
//!   child's are; `who` gives them this module's head.
//!
//! Each page starts with [`head`]: the run's breadcrumb and the call's
//! menu (Log | Context | Model | Tools).

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse as _, Response};
use daffy_core::Seq;
use daffy_core::control::{ErrorBody, WireEvent};
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::dashboard::Subject;
use daffy_core::fleet::procedures::{self as procs, Call, RunRow};
use daffy_core::logline;
use daffy_core::procedure::attribution::RunPath;
use daffy_core::procedure::journal::RunId;
use daffy_core::replica::{self, read};
use daffy_core::timefmt::Zone;

use super::{body, call_href, status_cell, title as run_title};
use crate::Fleet;
use crate::features::auth::Operator;
use crate::features::dashboard::agent::{EventNav, event_body};
use crate::features::dashboard::fleet_page::cost_cell;
use crate::features::dashboard::heads::Tab as Page;
use crate::features::dashboard::pages::AgentPage;
use crate::features::dashboard::ui::frame::{self, TabLink};
use crate::features::dashboard::ui::inline::link;
use crate::features::dashboard::ui::kv::{Item, KeyValues};
use crate::features::dashboard::ui::log::{Line, LogBlock};
use crate::features::dashboard::ui::{self, Html, Kind};
use crate::features::dashboard::{Dash, blocking, live, not_found};
use crate::fleet::error_body;

/// The call's menu, in its order: its log, then the agent's pages that
/// read its replica.
const MENU: [Page; 4] = [Page::Log, Page::Context, Page::Model, Page::Tools];

/// The call's path, when `call` is `c<n>-<k>` or `e<epoch>-c<n>-<k>` of
/// run `id`.
fn path(id: u64, call: &str) -> Option<RunPath> {
    RunPath::parse(&format!("run-{id}/{call}")).filter(|p| matches!(p, RunPath::Call { .. }))
}

/// A try of an agent call that its run's journal has.
struct Found {
    run: RunRow,
    /// Its entry in the journal of the try's epoch.
    entry: Call,
    now: Epoch,
}

/// The try's epoch against the run's.
enum Epoch {
    Current,
    /// An earlier one: the current epoch's entry `n`, `None` before the
    /// current epoch reaches call `n`.
    Earlier(Option<Box<Call>>),
}

/// The try `p`; `None`: no such run, an epoch the run has not reached,
/// or no agent call `n` in that epoch's journal.
fn find(db: &FleetDb, p: &RunPath) -> Result<Option<Found>, ErrorBody> {
    let RunPath::Call { run: RunId(id), epoch, n, .. } = *p else { return Ok(None) };
    let Ok(run) = procs::run(db.db(), id) else { return Ok(None) };
    if epoch > run.epoch {
        return Ok(None);
    }
    let journal = procs::journal_at(db.db(), id, epoch).map_err(|e| body(&e))?;
    let Some(entry) = journal.into_iter().find(|c| c.n == n && c.kind == "agent") else {
        return Ok(None);
    };
    let now = if epoch < run.epoch {
        let current = procs::journal(db.db(), id).map_err(|e| body(&e))?;
        Epoch::Earlier(current.into_iter().find(|c| c.n == n).map(Box::new))
    } else {
        Epoch::Current
    };
    Ok(Some(Found { run, entry, now }))
}

/// The page of try `k` of `p`'s call in epoch `epoch`.
fn try_href(p: &RunPath, epoch: u32, k: u32) -> String {
    match *p {
        RunPath::Call { run, n, .. } => call_href(&RunPath::Call { run, epoch, n, k }),
        RunPath::Script(_) => call_href(p),
    }
}

/// The start of the page `tab` of try `p`: the run's head with the call
/// in the breadcrumb, then the call's menu. `None` as [`find`].
pub(in super::super) fn head(
    db: &FleetDb,
    p: &RunPath,
    tab: Page,
) -> Result<Option<String>, ErrorBody> {
    Ok(find(db, p)?.map(|f| head_of(db, p, &f, tab)))
}

fn head_of(db: &FleetDb, p: &RunPath, f: &Found, tab: Page) -> String {
    let RunPath::Call { run: RunId(id), n, k, .. } = *p else { return String::new() };
    let description = procs::get(db.db(), &f.run.procedure, f.run.version)
        .map(|v| v.meta.description)
        .unwrap_or_default();
    let base = call_href(p);
    let call = format!("call {n} try {k}");
    let mut above = vec![(format!("/runs/{id}"), format!("#{id}"))];
    let name = match tab {
        Page::Log => call,
        Page::Event(seq) => {
            above.push((base.clone(), call));
            format!("event {seq}")
        }
        _ => {
            above.push((base.clone(), call));
            tab.title().to_owned()
        }
    };
    // One menu: the call's. The run's place is in the breadcrumb.
    let mut out = run_title(&f.run.procedure, &description, Some((&above, &name)));
    let shown = if matches!(tab, Page::Event(_)) { Page::Log } else { tab };
    let tabs: Vec<TabLink<'_>> = MENU
        .iter()
        .map(|t| TabLink {
            label: t.title(),
            href: if *t == Page::Log { base.clone() } else { format!("{base}{}", t.path()) },
            cur: *t == shown,
            badge: Html::default(),
        })
        .collect();
    out.push_str(frame::tabs("call-menu", &tabs).as_str());
    out
}

/// The call's summary (`call-summary`): its journal entry, the other
/// tries, the run, the cost and the replica; an earlier epoch's try, the
/// current epoch's entry `n` beside it.
fn summary(p: &RunPath, f: &Found, cost: Option<u64>) -> Html {
    let RunPath::Call { epoch, n, k, .. } = *p else { return Html::default() };
    let c = &f.entry;
    let mut tries = Html::text(&format!("{k} of {}", c.tries));
    for t in (1..=c.tries).filter(|t| *t != k) {
        tries =
            tries.then(&Html::text(" · ")).then(&link(&try_href(p, epoch, t), &format!("try {t}")));
    }
    let outcome = match (&c.outcome, &c.error_code) {
        (Some(o), Some(code)) => format!("{} {o} {code}", c.state),
        (Some(o), None) => format!("{} {o}", c.state),
        (None, _) => c.state.clone(),
    };
    let mut items = vec![
        Item::new("Call", Kind::Ident, format!("{n} {}", c.name)),
        Item::new("Try", Kind::Prose, tries),
        Item::new("State", Kind::Status, outcome),
        Item::new("Run", Kind::Status, status_cell(&f.run.status)),
        match cost {
            Some(c) => Item::new("Cost", Kind::Status, cost_cell(c, None)),
            None => Item::new("Cost", Kind::Status, ui::absent()),
        },
    ];
    if let Epoch::Earlier(now) = &f.now {
        let item = Item::new(
            "Epoch",
            Kind::Prose,
            format!("{epoch} of {}: the run restarted since", f.run.epoch),
        );
        items.push(match now {
            Some(e) if e.kind == "agent" => item.changed(
                Html::text(&format!("epoch {}: call {n} is {}, ", f.run.epoch, e.state)).then(
                    &link(
                        &try_href(p, f.run.epoch, e.tries.max(1)),
                        &format!("try {}", e.tries.max(1)),
                    ),
                ),
            ),
            Some(e) => item.changed(format!(
                "epoch {}: call {n} is a {} call, {}",
                f.run.epoch, e.kind, e.state
            )),
            None => item.changed(format!("epoch {}: no call {n} yet", f.run.epoch)),
        });
    }
    items.push(
        Item::new("Replica", Kind::Code, p.to_string())
            .note("read only: the log the run's VM replicated"),
    );
    KeyValues::new(Some("call-summary")).items(items).render()
}

/// The log page's `<main>`; `None` as [`find`].
pub(super) fn main(
    fleet: &Fleet,
    id: u64,
    call: &str,
    db: &FleetDb,
) -> Result<Option<String>, ErrorBody> {
    let Some(p) = path(id, call) else { return Ok(None) };
    let Some(f) = find(db, &p)? else { return Ok(None) };
    let file = replica::file(fleet.data(), &p.to_string());
    let limit = fleet.settings().page_events;
    // A try that pushed nothing yet has no replica: no lines.
    let events = if file.exists() {
        read::log_page(&file, &read::LogFilter::default(), None, limit).map_err(|e| {
            ErrorBody::new("replica", format!("cannot read the replica of {p}: {e}"), None)
        })?
    } else {
        Vec::new()
    };
    let cost = procs::run_costs(db.db(), id).unwrap_or_default().get(&p.to_string()).copied();
    let mut main = head_of(db, &p, &f, Page::Log);
    main.push_str(summary(&p, &f, cost).as_str());
    let (zone, base) = (Zone::utc(), call_href(&p));
    main.push_str(
        LogBlock::new("log")
            .lines(events.iter().map(|e| Line {
                id: format!("ev-{}", e.seq),
                event: logline::agent(&WireEvent::of(e), &zone),
                ts: e.ts,
                href: Some(format!("{base}/events/{}", e.seq)),
                more: None,
            }))
            .render()
            .as_str(),
    );
    Ok(Some(main))
}

/// The subject of `/runs/<run>/calls/<call>`'s pages.
fn subject(run: &str, call: &str) -> Option<Subject> {
    Subject::call(&path(run.parse().ok()?, call)?)
}

type Q = Query<Vec<(String, String)>>;

/// `GET /runs/<run>/calls/<call><page>`: one of the agent's pages
/// (`pages::CALL`) for the call; the 404 page as [`find`].
pub(super) async fn page(
    page: &'static AgentPage,
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path((run, call)): Path<(String, String)>,
    Query(q): Q,
) -> Response {
    let Some(s) = subject(&run, &call) else {
        return not_found(&d.fleet, &user, &headers, &uri).await;
    };
    let path = uri.path_and_query().map_or(uri.path(), |p| p.as_str()).to_owned();
    let title = page.title(&format!("run {run}: {call}"));
    let fleet = d.fleet.clone();
    let read = blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        (page.main)(&fleet, &db, &s, &q)
    });
    match read.await {
        Ok(Some(main)) => d.page(&user, &headers, &path, StatusCode::OK, &title, &main).await,
        Ok(None) => not_found(&d.fleet, &user, &headers, &uri).await,
        Err(e) => d.failed(&user, &headers, &path, &e).await,
    }
}

/// The stream of [`page`]; a reconnect resumes after `Last-Event-ID`.
pub(super) fn page_stream(
    page: &'static AgentPage,
    d: &Dash,
    headers: &HeaderMap,
    (run, call): (&str, &str),
    q: Vec<(String, String)>,
) -> Response {
    match subject(run, call) {
        Some(s) => live::subject_stream(d, headers, page, s, q),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// `GET /runs/<id>/calls/<call>/events/<seq>`: one event of the call's
/// log, as an agent's event page.
pub(super) async fn event_page(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    uri: Uri,
    Path((id, call, seq)): Path<(String, String, String)>,
) -> Response {
    let (Ok(id), Ok(seq)) = (id.parse::<u64>(), seq.parse::<u64>().map(Seq)) else {
        return not_found(&d.fleet, &user, &headers, &uri).await;
    };
    let Some(p) = path(id, &call) else {
        return not_found(&d.fleet, &user, &headers, &uri).await;
    };
    let fleet = d.fleet.clone();
    let read = blocking(move || {
        let db = fleet.reader().map_err(|e| error_body(&e))?;
        let Some(f) = find(&db, &p)? else { return Ok(None) };
        let file = replica::file(fleet.data(), &p.to_string());
        let found = read::event(&file, seq, fleet.settings().file_max.0).map_err(|e| {
            ErrorBody::new("replica", format!("cannot read the replica of {p}: {e}"), None)
        })?;
        let Some((event, blobs)) = found else { return Ok(None) };
        let (prev, next) = EventNav::around(&file, seq);
        let base = call_href(&p);
        let mut main = head_of(&db, &p, &f, Page::Event(seq.get()));
        let (log, events) = (base.clone(), format!("{base}/events"));
        main.push_str(&event_body(
            &EventNav { log: &log, events: &events, prev, next },
            &event,
            &blobs,
        ));
        Ok(Some(main))
    });
    let main = match read.await {
        Ok(Some(main)) => main,
        Ok(None) => return not_found(&d.fleet, &user, &headers, &uri).await,
        Err(e) => return d.failed(&user, &headers, uri.path(), &e).await,
    };
    let title = format!("run {id} {call} event {seq}");
    d.page(&user, &headers, uri.path(), StatusCode::OK, &title, &main).await
}
