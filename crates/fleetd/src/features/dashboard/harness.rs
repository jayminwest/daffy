//! The Harness page's parts above and beside the definition editor
//! (`fleetd/dashboard.md`, "Harness page"; artboard `Harness`): the
//! runtime, the loop with its poisoned steps, one row per hook with its
//! verdicts (a JS hook's source and last run), the plug-ins' sources, and
//! the "Definition fields" of Harness. The reads are
//! `daffy_core::fleet::dashboard::harness_view`; the editor (`definition`)
//! puts these parts on its page, and its stream replaces each.

use std::fmt::Write as _;

use daffy_core::Timestamp;
use daffy_core::control::ErrorBody;
use daffy_core::definition::Definition;
use daffy_core::fleet::dashboard::charts::Range;
use daffy_core::fleet::dashboard::{self as core, HarnessView, HookRow, Primitive, Subject};
use daffy_core::fleet::{AgentName, FleetDb};
use daffy_core::timefmt::{self, Zone};
use daffy_core::units::format_duration;
use serde_json::Value as Json;

use super::fleet_page::def_cell;
use super::heads::Tab;
use super::overview::{cells, status_cell};
use super::ui::block::{Show, h2, section};
use super::ui::inline::Tone;
use super::ui::kv::{Item, KeyValues};
use super::ui::notice::Line;
use super::ui::table::{Row, RowState, Table};
use super::ui::{self, Html, Kind as Content, Value};
use super::{charts, forms, primitives, who};
use crate::Fleet;
use crate::features::supervision::{self, View};

/// The parts of `name`'s Harness page: its charts over `range` (under the
/// notices), the left column's (above the editor) and the right column's
/// (under the versions). A read that fails is an error box in place of the
/// left parts: the editor still works.
pub(super) fn parts(
    fleet: &Fleet,
    db: &FleetDb,
    name: &AgentName,
    range: Range,
) -> (String, Html, Html) {
    read(fleet, db, name, range).unwrap_or_else(|e| {
        let error = section(Some("harness-runtime"), Show::All, &ui::notice::error(&e));
        (String::new(), error, Html::default())
    })
}

fn read(
    fleet: &Fleet,
    db: &FleetDb,
    name: &AgentName,
    range: Range,
) -> Result<(String, Html, Html), ErrorBody> {
    let s = primitives::subject(name);
    let opened = primitives::open(fleet, s.clone())?;
    let fields = primitives::fields(db, opened.as_ref(), Primitive::Harness)?;
    let Some(o) = opened else {
        let none = ui::empty(Some("harness-runtime"), "No definition loaded yet.");
        return Ok((String::new(), none, fields));
    };
    let view = supervision::view(fleet, db, name);
    let now = fleet.clock().now();
    let status = Some(view.status.clone());
    let h = core::harness_view(&o.store, db.db(), &o.subject, &o.effective, status, now)
        .map_err(|e| primitives::view_body(&e))?;
    let replica = o.store.db();
    let charts = charts::primitive(fleet, db, &s, replica, (Tab::Harness, range), |r| {
        charts::harness::rows(replica, &who::base(&s), r)
    })?;
    let left = runtime(&h, &view, now).then(&body(&s, &h, &o.effective.def, now));
    Ok((charts, left, fields))
}

/// The parts of every Harness page, an agent's or a child's: the loop,
/// the hooks and the plug-ins. A child's has no Clear.
pub(super) fn body(s: &Subject, h: &HarnessView, def: &Definition, now: Timestamp) -> Html {
    looped(s, h, now).then(&hooks(&who::base(s), &h.hooks, now)).then(&plugins(def))
}

/// `v`; more than one line: its first, which opens to the whole as a
/// code block.
fn source(v: &str) -> Html {
    match v.trim_end().split_once('\n') {
        Some((first, _)) => ui::inline::opens(&Html::text(first), &ui::text::code(v)),
        None => Html::text(v.trim_end()),
    }
}

/// "Runtime" (`harness-runtime`): agentd's binary, start and restarts
/// (`NRestarts` once supervision probed the unit, else the starts in the
/// log), the VM, replication and the definition's versions.
fn runtime(h: &HarnessView, v: &View, now: Timestamp) -> Html {
    let restarts = v.unit.as_ref().map_or_else(
        || format!("{} start{}", h.starts, if h.starts == 1 { "" } else { "s" }),
        |u| format!("NRestarts {}", u.n_restarts),
    );
    let agentd = h.agentd.as_ref().map_or_else(
        || ui::inline::tone("not started", Tone::Gray),
        |(at, binary)| {
            let at = timefmt::absolute(*at, &Zone::utc());
            Html::text(&format!("{binary}, started {at}, {restarts}"))
        },
    );
    let replication = h.replication.map(|(replicated, agent)| {
        let lag = agent.get().saturating_sub(replicated.get());
        format!("agent_seq {agent}, replicated {replicated}, lag {lag}")
    });
    let mut def = def_cell(h.running, h.latest);
    if let Some(at) = h.loaded_at {
        let _ = write!(def, ", loaded {}", timefmt::relative(at, now));
    }
    let list = KeyValues::new(Some("harness-runtime")).items([
        Item::new("agentd", Content::Prose, agentd),
        Item::new("VM", Content::Ident, v.vm.as_deref()),
        Item::new("Replication", Content::Prose, replication),
        Item::new("Definition", Content::Prose, def),
    ]);
    h2("Runtime").then(&list.render())
}

/// "Loop" (`harness-loop`): the status and the pause, the steps of this
/// turn of `limits.turn_steps`, `loop.max_parallel`, and each poisoned step
/// with its Clear (an agent's: a child's is read only).
fn looped(s: &Subject, h: &HarnessView, now: Timestamp) -> Html {
    let base = who::base(s);
    let status = h
        .status
        .as_ref()
        .map_or_else(|| Line::new().markup(&ui::absent()), |st| status_cell(st, now));
    let pause = h.pause.as_ref().map_or_else(
        || Line::new().text(", not paused"),
        |p| {
            let why = format!("paused by {}: {}", p.by, p.reason);
            Line::new().text(", ").link(&format!("{base}/events/{}", p.seq), &why)
        },
    );
    let limit = h.turn_limit.map_or_else(|| "none".to_owned(), |n| n.to_string());
    let back = who::href(s, Tab::Harness);
    let poisoned = if h.poisoned.is_empty() {
        Line::new().text("none")
    } else {
        let each = h.poisoned.iter().map(|step| {
            let clear = match s.child {
                Some(_) => Html::default(),
                None => forms::clear_poisoned(s.agent.as_str(), *step, &back),
            };
            Line::new()
                .text("step ")
                .link(&format!("{base}/events/{step}"), &step.to_string())
                .text(" ")
                .markup(&clear)
        });
        // A child's Clear is its agent's (A14).
        let line = who::read_only(s, Tab::Overview, "");
        let steps = each.reduce(|a, b| a.text(" ").then(&b)).unwrap_or_default();
        Line::new().in_tone(&steps, Tone::Red).markup(&line)
    };
    let list = KeyValues::new(Some("harness-loop")).items([
        Item::new("Status", Content::Prose, Html::from(status.then(&pause))),
        Item::new(
            "This turn",
            Content::Status,
            format!("step {} of turn_steps {limit}", h.turn_steps),
        ),
        Item::new("max_parallel", Content::Num, h.max_parallel.to_string()),
        Item::new("Poisoned", Content::Prose, Html::from(poisoned)),
    ]);
    h2("Loop").then(&list.render())
}

/// A hook's `cmd` cell: its command line, or `js` and its source.
fn command(table: &Json) -> Value {
    if let Some(js) = table.get("js").and_then(Json::as_str) {
        return Html::text("js: ").then(&source(js)).into();
    }
    let words: Vec<&str> = table
        .get("cmd")
        .and_then(Json::as_array)
        .map_or_else(Vec::new, |a| a.iter().filter_map(Json::as_str).collect());
    words.join(" ").into()
}

/// A hook's `match` cell: each filter as TOML writes it, or `all`.
fn filters(table: &Json) -> Value {
    let each: Vec<String> = table
        .get("match")
        .and_then(Json::as_object)
        .map(|m| m.iter().map(|(k, v)| format!("{k} = {v}")).collect())
        .unwrap_or_default();
    if each.is_empty() {
        ui::inline::tone("all", Tone::Gray).into()
    } else {
        each.join(", ").into()
    }
}

/// A hook's last verdict: the verdict (a link to its event), the reason,
/// the age, and a JS hook's run (time, runtime, console lines).
fn last(base: &str, r: &HookRow, now: Timestamp) -> Html {
    let Some(v) = &r.last else { return ui::inline::tone("none", Tone::Gray) };
    let name = serde_json::to_value(v.verdict).ok();
    let name = name.as_ref().and_then(Json::as_str).unwrap_or_default();
    let reason = if v.reason.is_empty() { String::new() } else { format!(": {}", v.reason) };
    let out = ui::inline::link(&format!("{base}/events/{}", v.seq), name)
        .then(&Html::text(&format!("{reason}, {}", timefmt::relative(v.ts, now))));
    match &v.js {
        Some(run) => {
            let logs = if run.logs.is_empty() { "(no console lines)" } else { &run.logs };
            let summary = Html::text(&format!("run {} ms, {}", run.duration_ms, run.runtime));
            out.then(&ui::inline::opens(&summary, &ui::text::code(logs)))
        }
        None => out,
    }
}

/// "Hooks" (`harness-hooks`): one row per hook of the running definition,
/// with its last verdict and its verdicts of the last 24 h by kind; amber
/// when those have a `block` or a `replace`.
fn hooks(base: &str, rows: &[HookRow], now: Timestamp) -> Html {
    let table = Table::new(None)
        .col("Point", Content::Ident)
        .col("Name", Content::Ident)
        .col("cmd", Content::Code)
        .col("match", Content::Code)
        .col("timeout", Content::Num)
        .col("on_error", Content::Status)
        .col("Last verdict", Content::Prose)
        .col("24 h", Content::Prose)
        .empty("No hooks.")
        .rows(rows.iter().map(|r| {
            let gate = ["block", "replace"].iter().any(|k| r.day.get(*k).is_some_and(|n| *n > 0));
            let day: Vec<String> = r.day.iter().map(|(k, n)| format!("{k} {n}")).collect();
            let text = |k: &str| r.table.get(k).and_then(Json::as_str).map(str::to_owned);
            Row::new()
                .state(gate.then_some(RowState::Warn))
                .cell(r.point.as_str())
                .cell(r.name.as_str())
                .cell(command(&r.table))
                .cell(filters(&r.table))
                .cell(text("timeout"))
                .cell(text("on_error"))
                .cell(last(base, r, now))
                .cell((!day.is_empty()).then(|| day.join(", ")))
        }));
    let head = h2(&format!("Hooks ({})", rows.len()));
    section(Some("harness-hooks"), Show::All, &head.then(&table.render()))
}

/// "Plug-ins" (`harness-plugins`): the context function's source and
/// timeout, and the sandbox's memory limit. The JS hooks are in "Hooks".
fn plugins(def: &Definition) -> Html {
    let js = def
        .context
        .js
        .as_deref()
        .map_or_else(|| ui::inline::tone("none: the default blocks", Tone::Gray), source);
    let list = KeyValues::new(Some("harness-plugins")).items([
        Item::new("context.js", Content::Code, js),
        Item::new("context.timeout", Content::Num, format_duration(def.context.timeout)),
        Item::new("plugins.memory_max", Content::Num, cells::size(def.plugins.memory_max.bytes())),
    ]);
    h2("Plug-ins").then(&list.render())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_hooks_cells_are_its_command_or_js_source_and_its_filters() {
        let html = |v: Value| match v {
            Value::Html(h) => h.into_string(),
            v => panic!("{v:?}"),
        };
        assert_eq!(command(&json!({"cmd": ["/bin/guard", "-x"]})), Value::from("/bin/guard -x"));
        let js = html(command(&json!({"js": "export default (e) => {\n  return 'allow';\n}"})));
        assert!(js.starts_with("js: <details><summary>export default (e) =&gt; {"), "{js}");
        assert!(js.contains("return &#39;allow&#39;;"), "{js}");
        assert_eq!(html(filters(&json!({"match": {}}))), "<span class=\"gray\">all</span>");
        assert_eq!(
            filters(&json!({"match": {"tools": ["bash"]}})),
            Value::from(r#"tools = ["bash"]"#)
        );
    }
}
