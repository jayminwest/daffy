//! A child's own pages (`fleetd/dashboard.md`, "Child pages", M9): the
//! Overview, Trigger, Harness and Log of a subagent or a subsession, read
//! only, from its own replica. Context, Model and Tools are the agent's
//! pages, rendered for the child's subject (`pages::CHILD`). Each starts
//! with the child's head (`who`): its breadcrumb under the agent's
//! Children and its own menu. No page has a form: where the agent's has
//! one, the child's says where to act (`who::read_only`).
//!
//! - Overview (artboard `ChildOverview`): a `lost` subsession's last
//!   committed step, the child's row of the Children table, the result
//!   item of a subsession that ended, the five cells and the last log
//!   lines.
//! - Log (artboard `Child`): the agent log page on the child's replica,
//!   paged back by `before`.
//! - `trigger`: the Trigger page; a subsession's is its task.
//! - `harness`: the Harness page; a subsession's is its narrowed
//!   definition (artboard `ChildHarness`).

mod harness;
mod trigger;

use daffy_core::children::{ChildPath, Kind};
use daffy_core::control::{ErrorBody, WireEvent};
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::dashboard::Subject;
use daffy_core::fleet::supervision::children::{self, Child};
use daffy_core::replica::read::{self, LogFilter};
use daffy_core::timefmt::Zone;
use daffy_core::{Timestamp, logline, replica};

pub(super) use self::harness::HARNESS;
pub(super) use self::trigger::TRIGGER;
use super::children::when_value;
use super::fleet_page::cost_cell;
use super::heads::Tab;
use super::pages::{AgentPage, Follows, Pairs};
use super::ui::Kind as Shown;
use super::ui::block::{Show, section};
use super::ui::kv::{Item, KeyValues};
use super::ui::log::{self as log_block, LogBlock};
use super::ui::notice::{Line, Look, para};
use super::ui::{self, Html};
use super::{agent, charts, overview, who};
use crate::Fleet;

/// The log lines the Overview shows.
const LINES: u32 = 10;

/// A child's Overview, `/agents/<a>/children/<c>`.
pub(super) const OVERVIEW: AgentPage = AgentPage {
    tab: Tab::Overview,
    main: overview_main,
    parts: &[
        "lost",
        "child-summary",
        "result",
        "cells-error",
        "cell-context",
        "cell-model",
        "cell-trigger",
        "cell-tools",
        "cell-harness",
    ],
    controls: false,
    follow: Some(Follows { id: "log", prefix: "ev-", page: Some(LINES as usize) }),
};

/// A child's log page, `/agents/<a>/children/<c>/log?before=<seq>`.
pub(super) const LOG: AgentPage = AgentPage {
    tab: Tab::Log,
    main: log_main,
    parts: &["lost", "child-summary"],
    controls: false,
    follow: Some(Follows { id: "log", prefix: "ev-", page: None }),
};

/// The child's summary (`child-summary`): its row of the Children table.
fn summary(c: &Child, now: Timestamp) -> Html {
    KeyValues::new(Some("child-summary"))
        .items([
            Item::new("Kind", Shown::Status, who::kind(c)),
            Item::new("Status", Shown::Status, c.status.to_uppercase()),
            Item::new("Model", Shown::Ident, c.model.as_deref()),
            Item::new("Upstream", Shown::Ident, c.upstream.as_deref()),
            Item::new("Steps", Shown::Status, c.steps.to_string()),
            Item::new("Started", Shown::Time, when_value(Some(c.started_at), now)),
            Item::new("Ended", Shown::Time, when_value(c.ended_at, now)),
            Item::new("Cost, 24 h", Shown::Status, cost_cell(c.cost_micros, None)),
            Item::new("Worktree", Shown::Code, c.worktree.as_deref()),
        ])
        .render()
}

pub(super) fn replica_body(path: &ChildPath, e: &impl std::fmt::Display) -> ErrorBody {
    ErrorBody::new("replica", format!("cannot read the replica of {path}: {e}"), None)
}

/// A lost subsession's last committed step (`lost`): what it did before
/// it was lost, its `step_started` and `step_completed` lines.
fn lost(fleet: &Fleet, s: &Subject, path: &ChildPath) -> Result<String, ErrorBody> {
    let file = replica::file(fleet.data(), &path.to_string());
    let last = children::last_step(&file).map_err(|e| replica_body(path, &e))?;
    let lead = Line::new().lead("LOST");
    let Some((step, done)) = last else {
        let line = lead.text(": it ended with no result and committed no step.");
        return Ok(ui::notice::alert(Some("lost"), &line).into_string());
    };
    let href = who::base(s);
    let line = lead
        .text(": it ended with no result. Its last committed step, what it did before it was lost, is step ")
        .markup(&who::event(s, step))
        .text(":");
    let max = fleet.settings().file_max.0;
    let mut items = Vec::new();
    for seq in [done, step] {
        let found = read::event(&file, seq, max).map_err(|e| replica_body(path, &e))?;
        if let Some((e, _)) = found {
            items.push(log_block::Line {
                id: format!("last-{}", e.seq),
                event: logline::agent(&WireEvent::of(&e), &Zone::utc()),
                ts: e.ts,
                href: Some(format!("{href}/events/{}", e.seq)),
                more: None,
            });
        }
    }
    let line = line.markup(&LogBlock::new("last-step").lines(items).render());
    Ok(ui::notice::alert(Some("lost"), &line).into_string())
}

/// The result item of a subsession that ended (`result`):
/// `subsession:<id>`, its status and its `inbox_received` in the
/// parent's log, a link to the parent's event page. Empty for a subagent
/// and a running subsession.
fn result(fleet: &Fleet, path: &ChildPath) -> Result<Html, ErrorBody> {
    let (Some(parent), Some(id)) = (path.parent(), path.step_id()) else {
        return Ok(no_result());
    };
    let file = replica::file(fleet.data(), &parent.to_string());
    let log = children::read(&file).map_err(|e| replica_body(&parent, &e))?;
    let Some(item) = log.items.get(&id) else {
        return Ok(no_result());
    };
    let at = who::event(&Subject::of(parent.clone()), item.seq);
    let line = Line::new()
        .text("Result: item ")
        .code(&format!("subsession:{id}"))
        .text(", ")
        .bold(&item.status.to_uppercase())
        .text(", at seq ")
        .markup(&at)
        .text(&format!(" of {parent}'s log."));
    Ok(para(Some("result"), Look::Plain, &line))
}

/// The empty result block (`result`) a live patch fills.
fn no_result() -> Html {
    section(Some("result"), Show::All, &Html::default())
}

/// A child's path, its row and its children's rows.
type Row<'a> = (&'a ChildPath, Child, Vec<Child>);

/// The child of `s`: its path, its row and its children's rows. `None`
/// for an agent, or a child the agent does not have.
fn row<'a>(fleet: &Fleet, db: &FleetDb, s: &'a Subject) -> Result<Option<Row<'a>>, ErrorBody> {
    let Some(path) = &s.child else { return Ok(None) };
    Ok(who::child(fleet, db, path)?.map(|(c, under)| (path, c, under)))
}

/// The page's top under the head: a lost subsession's last step, then
/// the summary.
fn top(fleet: &Fleet, s: &Subject, path: &ChildPath, c: &Child) -> Result<String, ErrorBody> {
    let mut out = lost_top(fleet, s, path, c)?;
    out.push_str(summary(c, fleet.clock().now()).as_str());
    Ok(out)
}

/// A lost subsession's last step; nothing for any other child.
fn lost_top(fleet: &Fleet, s: &Subject, path: &ChildPath, c: &Child) -> Result<String, ErrorBody> {
    if c.status == "lost" { lost(fleet, s, path) } else { Ok(String::new()) }
}

/// The child's events, newest first, before `before`: none without a
/// replica.
fn events(
    fleet: &Fleet,
    path: &ChildPath,
    filter: &LogFilter,
    before: Option<daffy_core::Seq>,
    limit: u32,
) -> Result<Vec<daffy_core::log::Event>, ErrorBody> {
    let file = replica::file(fleet.data(), &path.to_string());
    if !file.exists() {
        return Ok(Vec::new());
    }
    read::log_page(&file, filter, before, limit).map_err(|e| replica_body(path, &e))
}

fn overview_main(
    fleet: &Fleet,
    db: &FleetDb,
    s: &Subject,
    q: &Pairs,
) -> Result<Option<String>, ErrorBody> {
    let Some((path, c, under)) = row(fleet, db, s)? else { return Ok(None) };
    let mut main = who::child_head(fleet, &c, &under, Tab::Overview)?;
    main.push_str(&lost_top(fleet, s, path, &c)?);
    let a = s.agent.as_str();
    let what = format!("{a}'s Overview pauses or kills {a} and its children.");
    // The summary beside its result, as an agent's beside its controls.
    let side = result(fleet, path)?.then(&who::read_only(s, Tab::Overview, &what));
    let summary = summary(&c, fleet.clock().now());
    main.push_str(ui::two_pane(&summary, &side).as_str());
    main.push_str(&overview::cells(fleet, db, s, None, charts::range_of(q)));
    let events = events(fleet, path, &LogFilter::default(), None, LINES)?;
    let more = Line::new().link(&who::href(s, Tab::Log), "Log").text(": every event.");
    let follow = c.ended_at.is_none();
    let log = agent::log(&who::base(s), &events, follow);
    main.push_str(overview::recent_log(&log, &more).as_str());
    Ok(Some(main))
}

fn log_main(
    fleet: &Fleet,
    db: &FleetDb,
    s: &Subject,
    q: &Pairs,
) -> Result<Option<String>, ErrorBody> {
    let Some((path, c, under)) = row(fleet, db, s)? else { return Ok(None) };
    let mut main = who::child_head(fleet, &c, &under, Tab::Log)?;
    main.push_str(&top(fleet, s, path, &c)?);
    let before = agent::filter(q).1;
    let limit = fleet.settings().page_events;
    let events = events(fleet, path, &LogFilter::default(), before, limit)?;
    main.push_str(ui::block::h2("Log").as_str());
    main.push_str(agent::log(&who::base(s), &events, c.ended_at.is_none()).as_str());
    // A full page may have older events.
    if let Some(last) = events.last().filter(|_| events.len() >= limit as usize) {
        let q = agent::query(&agent::Filters::default(), Some(last.seq));
        main.push_str(agent::older(&format!("{}{q}", who::href(s, Tab::Log))).as_str());
    }
    Ok(Some(main))
}

/// `s` is a subsession: it has a task and a narrowed definition.
fn is_subsession(s: &Subject) -> bool {
    s.kind() == Kind::Subsession
}
