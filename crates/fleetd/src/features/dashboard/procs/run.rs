//! A procedure's runs (`/procedures/<name>/runs`) and one run
//! (`/runs/<id>`): its status, error, input and result, its journal (each
//! call's kind, name, state, outcome, duration and cost, an agent call's
//! tries linking to their logs), the earlier epochs' agent calls with
//! their tries' logs (after a restart), its passes and VMs, and its
//! actions (`act`). The run's cost is the budgets' (`runs.cost_micros`), each
//! call's the model proxy's rows of its path (epoch-aware, `RunPath`).
//! The run's own log lines are `lines`.

use std::collections::BTreeMap;

use daffy_core::Timestamp;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::procedures::{
    self as procs, Call, PassRow, ProcedureError, RunFilter, RunRow,
};
use daffy_core::procedure::attribution::RunPath;
use daffy_core::procedure::journal::RunId;

use super::{Tab, body, head, json_div, status_cell, took};
use crate::Fleet;
use crate::features::dashboard::fleet_page::cost_cell;
use crate::features::dashboard::lists::when_html;
use crate::features::dashboard::ui;
use crate::features::dashboard::ui::block::{Show, h2, section};
use crate::features::dashboard::ui::inline::{self, Tone, link, tone};
use crate::features::dashboard::ui::kv::{Item, KeyValues};
use crate::features::dashboard::ui::notice::Line;
use crate::features::dashboard::ui::table::{Row, RowState, Table};
use crate::features::dashboard::ui::{Html, Kind, Value};

/// How many runs a procedure's runs page shows.
const RUNS: usize = 100;

/// A table of `runs`, newest first; `named`: with each run's procedure.
pub(super) fn table(runs: &[RunRow], now: Timestamp, named: bool) -> String {
    let rows = runs.iter().map(|r| {
        let took = match (r.started_at, r.ended_at) {
            (Some(s), Some(e)) => Some(took(s, e)),
            (Some(s), None) => Some(format!("{} so far", took(s, now))),
            _ => None,
        };
        let mut row = Row::new()
            .id(format!("run-{}", r.run))
            .cell(link(&format!("/runs/{}", r.run), &format!("#{}", r.run)));
        if named {
            row = row.cell(link(&format!("/procedures/{}", r.procedure), &r.procedure));
        }
        row.cell(format!("v{}", r.version))
            .cell(r.trigger.as_str())
            .cell(r.actor.as_str())
            .cell(status_cell(&r.status))
            .cell(when_html(r.queued_at, now))
            .cell(took)
    });
    let mut table = Table::new(Some("runs")).stack().col("Run", Kind::Ident);
    if named {
        table = table.col("Procedure", Kind::Ident);
    }
    table
        .wide_col("Ver", Kind::Num)
        .wide_col("Trigger", Kind::Ident)
        .wide_col("By", Kind::Ident)
        .col("Status", Kind::Status)
        .col("Queued", Kind::Time)
        .col("Took", Kind::Num)
        .empty("No runs.")
        .rows(rows)
        .render()
        .into_string()
}

/// `None` for `NotFound` and its kin (the 404 page), else the error.
fn absent<T>(r: Result<T, ProcedureError>) -> Result<Option<T>, ErrorBody> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.code() == "not_found" => Ok(None),
        Err(e) => Err(body(&e)),
    }
}

/// `/procedures/<name>/runs`.
pub(super) fn runs_main(
    fleet: &Fleet,
    db: &FleetDb,
    name: &str,
) -> Result<Option<String>, ErrorBody> {
    let Some(v) = absent(procs::latest(db.db(), name))? else { return Ok(None) };
    let filter = RunFilter { procedure: Some(name.to_owned()), status: None, limit: RUNS };
    let Some(runs) = absent(procs::runs(db.db(), &filter))? else { return Ok(None) };
    let mut main = head(name, &v.meta.description, Tab::Runs, None);
    main.push_str(&table(&runs, fleet.clock().now(), false));
    Ok(Some(main))
}

/// What the run page reads.
struct View {
    run: RunRow,
    description: String,
    journal: Vec<Call>,
    passes: Vec<PassRow>,
    /// Per path (`run-<id>/c<n>-<k>`, `run-<id>/e<epoch>-c<n>-<k>`); none without the proxy's table.
    costs: BTreeMap<String, u64>,
    /// Each earlier epoch's agent calls, the newest epoch first.
    earlier: Vec<(u32, Vec<Call>)>,
    /// The `run-logs` block.
    lines: Html,
    now: Timestamp,
}

/// `/runs/<id>`.
pub(super) fn main(fleet: &Fleet, db: &FleetDb, id: u64) -> Result<Option<String>, ErrorBody> {
    let Some(run) = absent(procs::run(db.db(), id))? else { return Ok(None) };
    let description = procs::get(db.db(), &run.procedure, run.version)
        .map(|v| v.meta.description)
        .unwrap_or_default();
    let earlier = (1..run.epoch)
        .rev()
        .map(|e| {
            let calls = procs::journal_at(db.db(), id, e)?;
            Ok((e, calls.into_iter().filter(|c| c.kind == "agent").collect()))
        })
        .collect::<Result<_, ProcedureError>>()
        .map_err(|e| body(&e))?;
    let v = View {
        earlier,
        journal: procs::journal(db.db(), id).map_err(|e| body(&e))?,
        passes: procs::passes(db.db(), id).map_err(|e| body(&e))?,
        costs: procs::run_costs(db.db(), id).unwrap_or_default(),
        lines: super::lines::block(db.db(), id),
        now: fleet.clock().now(),
        run,
        description,
    };
    Ok(Some(render(&v)))
}

fn render(v: &View) -> String {
    let r = &v.run;
    let mut main =
        head(&r.procedure, &v.description, Tab::Run, Some((&[], &format!("#{}", r.run))));
    let error = match (&r.error_code, &r.error) {
        (None, None) => Html::default(),
        (code, error) => ui::notice::error(&ErrorBody::new(
            code.as_deref().unwrap_or_default(),
            error.clone().unwrap_or_default(),
            None,
        )),
    };
    main.push_str(section(Some("run-error"), Show::All, &error).as_str());
    let result = r.result.as_ref().map_or_else(
        || ui::empty(Some("run-result"), "No result yet."),
        |res| json_div("run-result", res),
    );
    // One column: the passes table is as wide as the page, not clipped
    // in a side pane.
    let left: Html = [
        summary(v),
        super::act::actions(r, v.journal.len()),
        passes(&v.passes, v.now),
        journal(v),
        earlier(v),
        h2("Result"),
        result,
        h2("Input"),
        json_div("run-input", &r.input),
        h2("Logs"),
        v.lines.clone(),
    ]
    .into_iter()
    .collect();
    main.push_str(left.as_str());
    main
}

fn summary(v: &View) -> Html {
    let r = &v.run;
    let opt = |t: Option<Timestamp>| Value::from(t.map(|t| when_html(t, v.now)));
    let took = match (r.started_at, r.ended_at) {
        (Some(s), Some(e)) => Some(took(s, e)),
        (Some(s), None) => Some(format!("{} so far", took(s, v.now))),
        _ => None,
    };
    let mut items = vec![
        Item::new("Status", Kind::Status, status_cell(&r.status)),
        Item::new(
            "Version",
            Kind::Ident,
            link(&format!("/procedures/{}", r.procedure), &format!("v{}", r.version)),
        ),
        Item::new("Trigger", Kind::Prose, format!("{} by {}", r.trigger, r.actor)),
        Item::new("Queued", Kind::Time, when_html(r.queued_at, v.now)),
        Item::new("Started", Kind::Time, opt(r.started_at)),
        Item::new("Ended", Kind::Time, opt(r.ended_at)),
        Item::new("Took", Kind::Num, took),
        Item::new("Epoch", Kind::Num, r.epoch.to_string()),
        Item::new("Depth", Kind::Num, r.depth.to_string()),
    ];
    if let Some(p) = r.parent_run {
        let at = r.fork_at.map(|n| format!(" at call {n}")).unwrap_or_default();
        let fork = Line::new().link(&format!("/runs/{p}"), &format!("#{p}")).text(&at);
        items.push(Item::new("Fork of", Kind::Prose, Html::from(fork)));
    }
    items.push(Item::new("Cost", Kind::Num, cost_cell(r.cost_micros, None)));
    KeyValues::new(Some("run-summary")).items(items).render()
}

/// The links to an agent call's tries, with the cost of each.
fn tries(v: &View, c: &Call) -> (Line, u64) {
    let mut links = Line::new();
    let mut cost = 0;
    for k in 1..=c.tries.max(1) {
        let path = RunPath::Call { run: RunId(v.run.run), epoch: v.run.epoch, n: c.n, k };
        cost += v.costs.get(&path.to_string()).copied().unwrap_or(0);
        if k > 1 {
            links = links.text(" ");
        }
        links = links.link(&super::call_href(&path), &format!("try {k}"));
    }
    (links, cost)
}

/// A journal row's Name: the call's name, then whether it was copied
/// from another run and how many tries it took.
fn name_cell(c: &Call) -> Html {
    let mut marks = Line::new();
    if let Some(from) = c.copied_from {
        marks = marks.text("copied from ").link(&format!("/runs/{from}"), &format!("#{from}"));
    }
    if c.tries > 1 {
        let sep = if c.copied_from.is_some() { ", " } else { "" };
        marks = marks.text(&format!("{sep}{} tries", c.tries));
    }
    let name = Line::new().text(&c.name);
    if c.copied_from.is_none() && c.tries <= 1 {
        return name.into();
    }
    name.hint(&marks).into()
}

fn journal(v: &View) -> Html {
    let rows = v.journal.iter().map(|c| {
        let (log, cost) = if c.kind == "agent" { tries(v, c) } else { (Line::new(), 0) };
        let mut outcome = c
            .outcome
            .as_deref()
            .map_or_else(|| Line::new().markup(&ui::absent()), |o| Line::new().text(o));
        // An error's code in red and its message under it, in the row's
        // red tint: what went wrong is read, not hovered for.
        if let Some(code) = &c.error_code {
            outcome = outcome.text(" ").markup(&inline::tone(code, Tone::Red));
            if let Some(msg) = c.error.as_deref().filter(|m| !m.is_empty()) {
                outcome = outcome.br().markup(&Kind::Prose.cell(msg));
            }
        }
        let state = c.error_code.is_some().then_some(RowState::Bad);
        Row::new()
            .id(format!("call-{}", c.n))
            .state(state)
            .cell(c.n.to_string())
            .cell(c.kind.as_str())
            .cell(name_cell(c))
            .cell(c.state.as_str())
            .cell(Html::from(outcome))
            .cell(c.ended_at.map(|e| took(c.started_at, e)))
            .cell(c.pass.to_string())
            .cell((cost > 0).then(|| cost_cell(cost, None)))
            .cell(Html::from(log))
            .cell(super::act::fork_here(&v.run, c.n))
    });
    let table = Table::new(Some("journal"))
        .stack()
        .col("#", Kind::Num)
        .col("Kind", Kind::Ident)
        .col("Name", Kind::Prose)
        .col("State", Kind::Status)
        .col("Outcome", Kind::Prose)
        .col("Took", Kind::Num)
        .col("Pass", Kind::Num)
        .col("Cost", Kind::Num)
        .col("Log", Kind::Prose)
        .col("", Kind::Status)
        .empty("No calls yet.")
        .rows(rows);
    h2("Journal").then(&table.render())
}

/// The agent calls of the run's earlier epochs (`earlier`), each try
/// linking its log page; nothing before a restart.
fn earlier(v: &View) -> Html {
    let rows: Vec<Row> = v
        .earlier
        .iter()
        .flat_map(|(e, calls)| calls.iter().map(move |c| (*e, c)))
        .map(|(e, c)| {
            let mut tries = Html::default();
            for k in 1..=c.tries.max(1) {
                let path = RunPath::Call { run: RunId(v.run.run), epoch: e, n: c.n, k };
                if !tries.is_empty() {
                    tries = tries.then(&Html::text(" "));
                }
                tries = tries.then(&link(&super::call_href(&path), &format!("try {k}")));
            }
            Row::new()
                .id(format!("earlier-{e}-{}", c.n))
                .cell(e.to_string())
                .cell(c.n.to_string())
                .cell(c.name.as_str())
                .cell(c.state.as_str())
                .cell(tries)
        })
        .collect();
    if rows.is_empty() {
        return Html::default();
    }
    let table = Table::new(Some("earlier"))
        .col("Epoch", Kind::Num)
        .col("#", Kind::Num)
        .col("Name", Kind::Ident)
        .col("State", Kind::Status)
        .col("Log", Kind::Prose)
        .rows(rows);
    h2("Earlier epochs").then(&table.render())
}

fn passes(passes: &[PassRow], now: Timestamp) -> Html {
    let rows = passes.iter().map(|p| {
        let seen = p.heartbeat.or(p.first_seen).map(|t| when_html(t, now));
        let end = match (&p.end, p.ended_at) {
            (Some(end), Some(at)) => Some(Html::text(&format!("{end} ")).then(&when_html(at, now))),
            (Some(end), None) => Some(Html::text(end)),
            _ => None,
        };
        let mut vm = Html::text(&p.vm);
        if p.vm_removed.is_some() {
            vm = vm.then(&tone(" (removed)", Tone::Gray));
        }
        if let Some(r) = p.runtime.as_deref().filter(|r| !r.is_empty()) {
            vm = vm.then(&tone(&format!(" {r}"), Tone::Gray));
        }
        Row::new()
            .id(format!("pass-{}", p.pass))
            .cell(
                Html::text(&p.pass.to_string())
                    .then(&tone(&format!(" (epoch {})", p.epoch), Tone::Gray)),
            )
            .cell(vm)
            .cell(when_html(p.created_at, now))
            .cell(seen)
            .cell(end)
    });
    let table = Table::new(Some("passes"))
        .stack()
        .col("Pass", Kind::Ident)
        .col("VM", Kind::Code)
        .wide_col("Started", Kind::Time)
        .wide_col("Last seen", Kind::Time)
        .col("End", Kind::Prose)
        .empty("No pass yet.")
        .rows(rows);
    h2("Passes").then(&table.render())
}
