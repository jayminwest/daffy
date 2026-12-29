//! The Tools pages (`fleetd/dashboard.md`, "Tools"): the gateway's
//! backends, catalog, grants and calls, read with
//! `daffy_core::fleet::gateway::admin`, which `daffy tools` calls too. No
//! artboard: the pages use the grid tables and forms of the others.
//!
//! - `GET /tools?q=<query>`: the backends with Refresh and Remove, the
//!   add-backend form with the integration hint, the catalog search (the
//!   gateway's BM25), and one row per catalog tool: name, the first line
//!   of its description, its mode (`ro` if MCP's `readOnlyHint` is true,
//!   else `rw`), `gone` in gray, and the agents that have it granted,
//!   in an open fold a backend. The name opens to the full description
//!   and the input schema.
//! - `GET /agents/<a>/tools`: the agent's Tools page (`agent`, M9): its
//!   steps, jobs and tools, then its grant rows (a granted one with
//!   Revoke, its reason required), the grant form with the catalog as its
//!   picker (each tool and each `<backend>.*`), and its last gateway
//!   calls, newest first, each linked to its step's event.
//! - `actions`: the posts of both pages.

mod actions;
mod agent;

use std::fmt::Write as _;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use daffy_core::Timestamp;
use daffy_core::control::ErrorBody;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::gateway::admin::{self, BackendView, GatewayError};
use daffy_core::timefmt::{self, Zone};
use serde::Deserialize;

pub(super) use self::agent::PAGE;
use self::agent::agent_main;
use super::page::query_value;
use super::ui::control::{Button, Input};
use super::ui::fields::{self, Form};
use super::ui::inline::Tone;
use super::ui::notice::Line;
use super::ui::table::{Row, RowState, Table};
use super::ui::{Html, Kind};
use super::{Dash, agent_href, forms, ui};
use crate::Fleet;
use crate::features::auth::Operator;
use crate::features::gateway::admin::body;

/// The Tools page's path.
const TOOLS: &str = "/tools";

/// The routes of both pages and their actions, for the dashboard's router.
pub(super) fn routes() -> Router<Dash> {
    Router::new()
        .route(TOOLS, get(tools_page))
        .route("/tools/backends", post(actions::add))
        .route("/tools/backends/{backend}/remove", post(actions::remove))
        .route("/tools/backends/{backend}/refresh", post(actions::refresh))
        .route("/agents/{agent}/tools/grant", post(actions::grant))
        .route("/agents/{agent}/tools/revoke", post(actions::revoke))
}

/// A refusal of `admin` in the dashboard's words: what to do is on a page,
/// not a `daffy tools` command.
pub(super) fn refusal(e: &GatewayError) -> ErrorBody {
    let mut b = body(e);
    match e {
        GatewayError::NoBackend { .. } => {
            b.hint = Some("The Tools page lists the backends; add one there.".into());
        }
        GatewayError::NoTool { backend, .. } => {
            b.hint = Some(format!(
                "The Tools page lists the catalog; Refresh {backend} there to update it."
            ));
        }
        _ => {}
    }
    b
}

/// The path of `agent`'s tools page.
fn agent_tools(agent: &str) -> String {
    format!("{}/tools", agent_href(agent))
}

/// The page with `query` (`/tools?q=<query>`).
fn tools_path(query: &str) -> String {
    if query.is_empty() { TOOLS.to_owned() } else { format!("{TOOLS}?q={}", query_value(query)) }
}

/// The first line of `text`.
fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("")
}

/// `t` as its age, with its time as the title; `never` for none.
fn age(t: Option<Timestamp>, now: Timestamp) -> Html {
    t.map_or_else(
        || ui::inline::tone("never", Tone::Gray),
        |t| ui::inline::titled(&timefmt::relative(t, now), &timefmt::absolute(t, &Zone::utc())),
    )
}

/// An alert a backend whose last refresh failed (`backend-error-<b>`):
/// a state to act on (Refresh, or fix its integration). Not a column of
/// the table: beside the URL it left the URL a third of the row at
/// tablet widths, on three lines (daffy-eef98d).
fn backend_errors(backends: &[BackendView]) -> String {
    let alert = |b: &BackendView, e: &str| {
        let id = format!("backend-error-{}", b.name);
        let line =
            Line::new().lead(&format!("Refresh of backend {} failed:", b.name)).text(" ").text(e);
        ui::notice::alert(Some(&id), &line).into_string()
    };
    backends.iter().filter_map(|b| b.error.as_deref().map(|e| alert(b, e))).collect()
}

/// The backends, each with its age and its buttons; one whose last
/// refresh failed is a bad row (its error is in [`backend_errors`]).
fn backends_table(backends: &[BackendView], back: &str, now: Timestamp) -> String {
    let rows = backends.iter().map(|b| {
        Row::new()
            .id(format!("backend-{}", b.name))
            .state(b.error.is_some().then_some(RowState::Bad))
            .cell(b.name.as_str())
            .cell(b.url.as_str())
            .cell(b.tools.to_string())
            .cell(age(b.refreshed_at, now))
            .cell(forms::backend_buttons(&b.name, back))
    });
    let mut table = Table::new(Some("backends"))
        .stack()
        .col("Backend", Kind::Ident)
        .wide_col("URL", Kind::Code)
        .col("Tools", Kind::Num)
        .col("Refreshed", Kind::Time);
    // Refresh and Remove: none for a read-only operator (`fleetd/auth.md`,
    // "Writes").
    if ui::limits::writes() {
        table = table.col("", Kind::Status);
    }
    table.empty("No backends.").rows(rows).render().into_string()
}

/// `1 tool`, `n tools`.
fn tools_count(n: usize) -> String {
    if n == 1 { "1 tool".to_owned() } else { format!("{n} tools") }
}

/// The catalog grouped by backend (`#catalog`): a fold, open, a backend,
/// `<backend> (n tools)`, its tools' table in it. The backends are in the
/// order of each one's first tool, so under a search the best match's
/// comes first, and each keeps its tools' order.
fn catalog(tools: &[admin::CatalogTool]) -> Html {
    let mut groups: Vec<(&str, Vec<&admin::CatalogTool>)> = Vec::new();
    for t in tools {
        match groups.iter_mut().find(|(b, _)| *b == t.view.backend) {
            Some((_, ts)) => ts.push(t),
            None => groups.push((&t.view.backend, vec![t])),
        }
    }
    let body = if groups.is_empty() {
        catalog_table(&[])
    } else {
        groups
            .iter()
            .map(|(b, ts)| {
                let summary = format!("{b} ({})", tools_count(ts.len()));
                ui::block::folded(&summary, true, &catalog_table(ts))
            })
            .collect()
    };
    ui::block::section(Some("catalog"), ui::block::Show::All, &body)
}

fn catalog_table(tools: &[&admin::CatalogTool]) -> Html {
    let rows = tools.iter().map(|t| {
        let v = &t.view;
        // A write stands out: amber, as a call that changes something.
        let mode = if v.read_only {
            ui::inline::tone("ro", Tone::Green)
        } else {
            ui::inline::tone("rw", Tone::Amber)
        };
        let mut name = Html::text(&v.tool);
        if v.gone_at.is_some() {
            name = name.then(&ui::inline::tone(" gone", Tone::Gray));
        }
        let body = ui::text::prose(&v.description).then(&ui::json::view(&t.input_schema));
        let granted = t.granted.iter().enumerate().fold(Html::default(), |out, (i, a)| {
            let out = if i == 0 { out } else { out.then(&Html::text(", ")) };
            out.then(&ui::inline::link(&agent_tools(a), a))
        });
        Row::new()
            .id(format!("tool-{}", v.tool))
            .cell(ui::inline::opens(&name, &body))
            .cell(mode)
            .cell(first_line(&v.description))
            .cell(granted)
    });
    Table::new(None)
        .stack()
        .col("Tool", Kind::Prose)
        .col("Mode", Kind::Status)
        .wide_col("Description", Kind::Prose)
        .col("Granted to", Kind::Prose)
        .empty("No tools.")
        .rows(rows)
        .render()
}

/// The Tools page's `<main>` from `db` (a reader): the catalog of `query`,
/// with `top` under its title. `GET /tools`, and the page of a refused
/// action there.
pub(super) fn main(
    fleet: &Fleet,
    db: &FleetDb,
    query: &str,
    top: &str,
) -> Result<String, ErrorBody> {
    let backends = admin::backends(db.db()).map_err(|e| refusal(&e))?;
    let tools = admin::catalog(db.db(), query).map_err(|e| refusal(&e))?;
    let back = tools_path(query);
    let errors = backend_errors(&backends);
    let mut main = format!("{}{top}{errors}{}", ui::block::h1("Tools"), ui::block::h2("Backends"));
    main.push_str(&backends_table(&backends, &back, fleet.clock().now()));
    main.push_str(forms::add_backend(&back).as_str());
    let search = Input::search("q")
        .value(query)
        .size(32)
        .placeholder("words of a name or description")
        .aria_label("search the catalog")
        .html()
        .then(&Button::new("Search").html());
    let shown = tools_count(tools.len());
    let matching = if query.is_empty() { "" } else { " matching" };
    let head = format!("Catalog ({shown}{matching})");
    main.push_str(ui::block::h2(&head).as_str());
    let _ = writeln!(main, "{}", fields::get(Some("search"), Form::Bar, TOOLS, &search));
    main.push_str(catalog(&tools).as_str());
    Ok(main)
}

#[derive(Deserialize)]
struct Search {
    #[serde(default)]
    q: String,
}

/// `GET /tools?q=<query>`.
async fn tools_page(
    State(d): State<Dash>,
    Operator(user): Operator,
    headers: HeaderMap,
    Query(s): Query<Search>,
) -> Response {
    let query = s.q.trim().to_owned();
    let path = tools_path(&query);
    d.list(&user, &headers, &path, "Tools", move |f, db| main(f, db, &query, "")).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tools_path_keeps_its_query() {
        assert_eq!(tools_path(""), "/tools");
        assert_eq!(tools_path("create issue"), "/tools?q=create%20issue");
        assert_eq!(first_line("one\ntwo"), "one");
        assert_eq!(first_line(""), "");
        assert!(age(None, Timestamp(0)).as_str().contains("never"));
        assert!(age(Some(Timestamp(0)), Timestamp(180_000)).as_str().contains(">3m ago<"));
    }

    fn tool(name: &str) -> admin::CatalogTool {
        admin::CatalogTool {
            view: admin::ToolView {
                tool: name.to_owned(),
                backend: name.split('.').next().unwrap_or_default().to_owned(),
                description: String::new(),
                read_only: true,
                gone_at: None,
                status: None,
            },
            input_schema: serde_json::json!({}),
            granted: Vec::new(),
        }
    }

    #[test]
    fn the_catalog_is_grouped_by_backend_in_the_order_of_each_ones_first_tool() {
        // A search's order: the best match's backend first.
        let tools = ["linear.search", "github.get_me", "linear.create", "github.list"].map(tool);
        let html = catalog(&tools).into_string();
        assert!(html.starts_with("<div id=\"catalog\">\n"), "{html}");
        let at = |s: &str| html.find(s).unwrap_or_else(|| panic!("{s} in {html}"));
        let linear = at("<details class=\"more\" open><summary>linear (2 tools)</summary>");
        let github = at("<details class=\"more\" open><summary>github (2 tools)</summary>");
        assert!(
            linear < at("tool-linear.search")
                && at("tool-linear.search") < at("tool-linear.create")
        );
        assert!(at("tool-linear.create") < github && github < at("tool-github.get_me"));
        assert!(at("tool-github.get_me") < at("tool-github.list"));
        let one = catalog(&[tool("github.get_me")]).into_string();
        assert!(one.contains("<summary>github (1 tool)</summary>"), "{one}");
        assert!(catalog(&[]).as_str().contains("No tools."));
    }
}
