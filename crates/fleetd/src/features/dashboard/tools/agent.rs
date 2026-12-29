//! The agent's Tools page (`fleetd/dashboard.md`, "Tools page"; M9),
//! `GET /agents/<a>/tools` (artboard `AgentTools`): what the agent can do,
//! and what it does now. In one column the steps in flight, the running
//! background jobs, the last tool steps and the built-in tools enabled,
//! each with its description (`daffy_core::fleet::dashboard::tools_view`),
//! then the M5 page: the gateway grants (a granted one with Revoke), the
//! grant form with the catalog as its picker and the last [`CALLS`]
//! gateway calls (`daffy_core::fleet::gateway::admin`), then the
//! "Definition fields" of Tools. Each table is a part of the page's
//! stream.

use std::time::Duration;

use daffy_core::Timestamp;
use daffy_core::children::{ChildPath, Kind};
use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::dashboard::charts::Range;
use daffy_core::fleet::dashboard::{self as core, Primitive, Subject, ToolsView};
use daffy_core::fleet::gateway::admin::{self, BackendView, CallView, GrantView};
use daffy_core::units::format_duration;

use super::super::charts;
use super::super::heads::Tab;
use super::super::lists::when_html;
use super::super::pages::{AgentPage, Pairs};
use super::super::ui::block::{Show, h2, section};
use super::super::ui::inline::Tone;
use super::super::ui::notice::{Line, Look, para};
use super::super::ui::table::{Row, RowState, Table};
use super::super::ui::{self, Html, Kind as Content, Value};
use super::super::{forms, primitives, who};
use super::{agent_tools, first_line, refusal};
use crate::Fleet;

/// The calls the agent's tools page shows.
pub(in super::super) const CALLS: u32 = 50;

/// The Tools page.
pub(in super::super) const PAGE: AgentPage = AgentPage {
    tab: Tab::Tools,
    main: page_main,
    parts: &[
        "tools-flight",
        "tools-jobs",
        "tools-recent",
        "grants",
        "picks",
        "calls",
        "tools-enabled",
        "fields",
    ],
    controls: false,
    follow: None,
};

fn page_main(
    fleet: &Fleet,
    db: &FleetDb,
    s: &Subject,
    q: &Pairs,
) -> Result<Option<String>, ErrorBody> {
    agent_main(fleet, db, s, charts::range_of(q), "")
}

/// `text` in a gray line with the part's `id`.
fn gray(id: &str, text: &str) -> Html {
    ui::empty(Some(id), text)
}

/// Milliseconds as seconds with a tenth: `0.2s`.
fn seconds(ms: u64) -> String {
    format!("{}.{}s", ms / 1000, ms % 1000 / 100)
}

/// "In flight" (`tools-flight`): each step started and not completed.
fn in_flight(href: &str, v: &ToolsView, now: Timestamp) -> Html {
    let rows = v.in_flight.iter().map(|f| {
        let tool = f
            .tool
            .as_deref()
            .map_or_else(|| Value::from(ui::inline::tone("model", Tone::Gray)), Value::from);
        Row::new()
            .cell(step_link(href, f.step_id))
            .cell(tool)
            .cell(f.detail.as_str())
            .cell(f.attempt.to_string())
            .cell(when_html(f.started, now))
    });
    let table = Table::new(None)
        .col("Step", Content::Ident)
        .col("Tool", Content::Ident)
        .col("Detail", Content::Code)
        .col("Attempt", Content::Num)
        .col("Started", Content::Time)
        .rows(rows);
    let head = h2(&format!("In flight ({})", v.in_flight.len()));
    section(Some("tools-flight"), Show::All, &head.then(&table.render()))
}

/// The characters of a recent step's detail its row shows.
const DETAIL: usize = 80;

/// A step's detail in a row: its first line, at most [`DETAIL`]
/// characters and `…`, the whole in its title when cut.
fn preview(detail: &str) -> Html {
    let first = detail.lines().next().unwrap_or_default();
    match first.char_indices().nth(DETAIL) {
        Some((end, _)) => ui::inline::titled(&format!("{}\u{2026}", &first[..end]), detail),
        None if first.len() < detail.trim_end().len() => {
            ui::inline::titled(&format!("{first}\u{2026}"), detail)
        }
        None => Html::text(first),
    }
}

/// The link to the event of step `n` under `href`.
fn step_link(href: &str, n: impl std::fmt::Display) -> Html {
    let n = n.to_string();
    ui::inline::link(&format!("{href}/events/{n}"), &n)
}

/// "Background jobs" (`tools-jobs`): each running job and its runtime
/// against `tools.background.max_runtime`.
fn jobs(href: &str, v: &ToolsView, now: Timestamp) -> Html {
    let max = format_duration(v.max_runtime);
    let rows = v.background.iter().map(|j| {
        let ran = u64::try_from(now.as_millis().saturating_sub(j.started.as_millis())).unwrap_or(0);
        Row::new()
            .cell(step_link(href, j.step_id))
            .cell(j.command.as_str())
            .cell(when_html(j.started, now))
            .cell(format!(
                "{} of max_runtime {max}",
                format_duration(Duration::from_secs(ran / 1000))
            ))
    });
    let table = Table::new(None)
        .col("Step", Content::Ident)
        .col("Command", Content::Code)
        .col("Started", Content::Time)
        .col("Runtime", Content::Num)
        .rows(rows);
    let head = h2(&format!("Background jobs ({})", v.background.len()));
    section(Some("tools-jobs"), Show::All, &head.then(&table.render()))
}

/// "Recent tool steps" (`tools-recent`): newest first; an `error`,
/// `blocked` or `poisoned` outcome red.
fn recent(href: &str, v: &ToolsView, now: Timestamp) -> Html {
    let rows = v.recent.iter().map(|s| {
        let red = matches!(s.outcome.as_str(), "error" | "blocked" | "poisoned");
        Row::new()
            .state(red.then_some(RowState::Bad))
            .cell(when_html(s.started, now))
            .cell(step_link(href, s.step_id))
            .cell(s.tool.as_str())
            .cell(s.outcome.as_str())
            .cell(s.duration_ms.map(seconds))
            .cell(preview(&s.detail))
    });
    let table = Table::new(Some("tools-recent"))
        .stack()
        .col("Time", Content::Time)
        .col("Step", Content::Ident)
        .col("Tool", Content::Ident)
        .col("Outcome", Content::Status)
        .col("Duration", Content::Num)
        .wide_col("Detail", Content::Code)
        .empty("No tool steps.")
        .rows(rows);
    h2("Recent tool steps").then(&table.render())
}

/// "Enabled" (`tools-enabled`): `tools.enabled`, each with the first line of
/// its description in the model's tools array.
fn enabled(v: &ToolsView) -> Html {
    let rows = v.enabled.iter().map(|tool| {
        let about = v.descriptions.get(tool).map_or_else(
            || Value::from(ui::inline::tone("not in the prefix yet", Tone::Gray)),
            |d| Value::from(d.as_str()),
        );
        Row::new().cell(tool.as_str()).cell(about)
    });
    let table = Table::new(None)
        .col("Tool", Content::Ident)
        .col("Description", Content::Prose)
        .empty("No built-in tools.")
        .rows(rows);
    let hint = Line::new().text("The gateway's grants are under Grants.");
    let head = h2(&format!("Enabled ({})", v.enabled.len()));
    let body = head.then(&table.render()).then(&para(None, Look::Hint, &hint));
    section(Some("tools-enabled"), Show::All, &body)
}

/// The grants of `s`: a revoked one with its reason (a column only when
/// one is revoked); on an agent's page a granted one with Revoke behind a
/// disclosure, so the rows stay one line until one is asked for. On a
/// phone its rows are blocks (`stack`), so Revoke stays. A read-only
/// operator has no Revoke (`fleetd/auth.md`, "Writes").
fn grants_table(s: &Subject, grants: &[GrantView], now: Timestamp) -> Html {
    let (agent, back) = (s.agent.as_str(), agent_tools(s.agent.as_str()));
    let reasons = grants.iter().any(|g| g.revoked_at.is_some());
    let actions =
        s.child.is_none() && ui::limits::writes() && grants.iter().any(|g| g.revoked_at.is_none());
    let rows = grants.iter().map(|g| {
        let (state, by, at) = match &g.revoked_at {
            Some(at) => {
                (ui::inline::tone("revoked", Tone::Red), g.revoked_by.as_deref(), Some(*at))
            }
            None => {
                (ui::inline::tone("granted", Tone::Green), g.granted_by.as_deref(), g.granted_at)
            }
        };
        let state = match &g.from {
            Some(a) => state.then(&ui::inline::tone(&format!(" from {a}"), Tone::Gray)),
            None => state,
        };
        let mut row = Row::new()
            .cell(g.pattern.as_str())
            .cell(state)
            .cell(by)
            .cell(at.map(|t| when_html(t, now)));
        if reasons {
            row = row.cell(g.revoked_at.and(g.reason.as_deref()));
        }
        if actions {
            let revoke = g.revoked_at.is_none().then(|| {
                let form = forms::revoke(agent, &g.pattern, &back);
                ui::inline::opens(&Html::text("Revoke\u{2026}"), &form)
            });
            row = row.cell(revoke.unwrap_or_default());
        }
        row
    });
    let mut table = Table::new(Some("grants"))
        .stack()
        .col("Pattern", Content::Ident)
        .col("State", Content::Status)
        .col("By", Content::Ident)
        .col("When", Content::Time);
    if reasons {
        table = table.col("Reason", Content::Prose);
    }
    if actions {
        // A disclosure that opens to a form, as a catalog tool opens to
        // its schema: prose, so the open form may take lines (invariant 4).
        table = table.col("Action", Content::Prose);
    }
    table.empty("No grants.").rows(rows).render()
}

/// The grant picker's options: each backend's `<backend>.*`, then each
/// tool that is not gone, with the first line of its description.
fn picks(backends: &[BackendView], tools: &[admin::ToolView]) -> Vec<(String, String)> {
    let every =
        backends.iter().map(|b| (format!("{}.*", b.name), format!("every tool of {}", b.name)));
    let each = tools
        .iter()
        .filter(|t| t.gone_at.is_none())
        .map(|t| (t.tool.clone(), first_line(&t.description).to_owned()));
    every.chain(each).collect()
}

fn calls_table(href: &str, calls: &[CallView], now: Timestamp) -> Html {
    let rows = calls.iter().rev().map(|c| {
        let outcome = match c.outcome.as_deref() {
            Some("ok") => Value::from("ok"),
            Some(o) => ui::inline::tone(o, Tone::Amber).into(),
            None => ui::inline::tone(&c.state, Tone::Gray).into(),
        };
        // The step and the call's number in it: one identifier, left as the tool.
        let step = step_link(href, c.step_id).then(&Html::text(&format!(" #{}", c.n)));
        Row::new()
            .cell(when_html(c.started_at, now))
            .cell(step)
            .cell(c.tool.as_str())
            .cell(outcome)
            .cell(c.duration_ms.map(|ms| format!("{ms}ms")))
    });
    Table::new(Some("calls"))
        .stack()
        .col("Time", Content::Time)
        .col("Step #n", Content::Ident)
        .col("Tool", Content::Ident)
        .col("Outcome", Content::Status)
        .col("Duration", Content::Num)
        .empty("No calls.")
        .rows(rows)
        .render()
}

/// `s`'s tools page `<main>` from `db` (a reader), its charts over
/// `range`, with `top` under its title. `GET /agents/<a>/tools`, and the
/// page of a refused action there.
/// A child's page has its own path's calls and its lineage's grants, and
/// no form.
pub(in super::super) fn agent_main(
    fleet: &Fleet,
    db: &FleetDb,
    s: &Subject,
    range: Range,
    top: &str,
) -> Result<Option<String>, ErrorBody> {
    let Some(mut main) = who::head(fleet, db, s, Tab::Tools)? else { return Ok(None) };
    let (path, href) = (who::name(s), who::base(s));
    let opened = primitives::open(fleet, s.clone())?;
    let now = fleet.clock().now();
    let view = match &opened {
        Some(o) => Some(
            core::tools_view(&o.store, db.db(), &o.subject, &o.effective.def, now)
                .map_err(|e| primitives::view_body(&e))?,
        ),
        None => None,
    };
    // A subsession has no grant rows: it has its parent's (A9).
    let parent =
        s.child.as_ref().filter(|c| c.kind() == Kind::Subsession).and_then(ChildPath::parent);
    let grantee = parent.map_or_else(|| path.clone(), |p| p.to_string());
    // A run's agent call holds no grants: it has gateway reads only (K7).
    let grants = match s.run_call() {
        Some(_) => Vec::new(),
        None => admin::grants(db.db(), &grantee).map_err(|e| refusal(&e))?,
    };
    let calls = admin::calls(db.db(), &path, CALLS).map_err(|e| refusal(&e))?;
    main.push_str(top);
    if let Some(o) = &opened {
        let replica = o.store.db();
        main.push_str(&charts::primitive(fleet, db, s, replica, (Tab::Tools, range), |r| {
            charts::tools::rows(db, replica, &path, r)
        })?);
    }
    let none = "No definition loaded yet.";
    let mut left: Html = match &view {
        Some(v) => {
            [in_flight(&href, v, now), jobs(&href, v, now), recent(&href, v, now), enabled(v)]
                .into_iter()
                .collect()
        }
        None => ["tools-flight", "tools-jobs", "tools-recent", "tools-enabled"]
            .into_iter()
            .map(|id| gray(id, none))
            .collect(),
    };
    left.push(&h2("Grants"));
    left.push(&grants_table(s, &grants, now));
    if s.child.is_some() {
        left.push(&who::read_only(s, Tab::Tools, "Its grants are its agent's."));
    } else {
        let backends = admin::backends(db.db()).map_err(|e| refusal(&e))?;
        let tools = admin::tools(db.db(), "", None).map_err(|e| refusal(&e))?;
        let agent = s.agent.as_str();
        left.push(&forms::grant(agent, picks(&backends, &tools), &agent_tools(agent)));
    }
    left.push(&Html::text("\n"));
    left.push(&h2("Gateway calls"));
    left.push(&calls_table(&href, &calls, now));
    // One column: the tables use the whole width.
    left.push(&primitives::fields(db, opened.as_ref(), Primitive::Tools)?);
    main.push_str(left.as_str());
    Ok(Some(main))
}
