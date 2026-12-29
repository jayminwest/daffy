//! The Harness page's `<main>` (artboards `Harness`, `Definition`): the
//! agent's heading, the refusal boxes and a status line of the running
//! and latest versions, then one column: the harness parts, the
//! "Definition fields", the other agents' running and latest versions,
//! then the editor at the page's width, the diff and one page of the
//! versions. The other agents are a short block: beside the editor they
//! would leave a void as tall as the editor (`fleetd/dashboard-design.md`,
//! "Layouts").

use daffy_core::control::ErrorBody;
use daffy_core::fleet::definitions::VersionMeta;
use daffy_core::timefmt::{self, Zone};

use super::{Draft, Note, Other, Sources, page_path, post_path};
use crate::features::dashboard::agent_href;
use crate::features::dashboard::heads::{self, Tab};
use crate::features::dashboard::ui::block::{Show, h2, section};
use crate::features::dashboard::ui::control::{Button, Input};
use crate::features::dashboard::ui::fields::{self, Form, Validated};
use crate::features::dashboard::ui::inline::{self, Tone};
use crate::features::dashboard::ui::log::{self, Mark};
use crate::features::dashboard::ui::notice::{Line, Look, para};
use crate::features::dashboard::ui::table::{Row, RowState, Table};
use crate::features::dashboard::ui::{self, Html, Kind, Value};
use crate::html::escape;

/// A refusal (`refusal`): its first line in red with its code, the other
/// lines (the fields a check named) below, and the hint.
pub(in crate::features::dashboard) fn refusal(e: &ErrorBody) -> String {
    ui::notice::refusal(Some("refusal"), e).into_string()
}

/// The status line under the notices (`def-summary`): what the agent
/// runs, the latest version and what a save writes. It holds nothing of the
/// draft: the live updates replace it.
fn summary(agent: &str, s: &Sources) -> String {
    let latest = &s.latest.meta;
    let line = match s.head.running {
        Some(v) => Line::new().text(&format!("{agent} runs ")).bold(&format!("v{v}")),
        None => Line::new().text(&format!("{agent} has loaded no version yet")),
    };
    let line = line
        .text(". The latest is ")
        .bold(&format!("v{}", latest.version))
        .text(&format!(
            " (sha256:{}), saved {} by {}. Save writes ",
            &latest.sha256.hex()[..12],
            timefmt::absolute(latest.saved_at, &Zone::utc()),
            latest.saved_by,
        ))
        .bold(&format!("v{}", latest.version + 1))
        .text(" to fleet.db; agentd picks it up at its next definition sync and logs ")
        .code("definition_loaded")
        .text(" with the new version.");
    ui::notice::status(Some("def-summary"), &line).into_string()
}

/// The `<main>` of `agent`'s page.
pub(in crate::features::dashboard) fn render(
    agent: &str,
    s: &Sources,
    draft: Option<Draft>,
    note: &Note,
) -> String {
    let latest = &s.latest.meta;
    let draft = draft.unwrap_or_else(|| Draft {
        text: s.latest.text.clone(),
        comment: String::new(),
        base: None,
    });
    let base = draft.base.unwrap_or(latest.version);
    let path = escape(&post_path(agent));
    let mut main = heads::agent_head(agent, &s.head, &s.status, Tab::Harness);
    if let Some(w) = &s.warning {
        let line = Line::new().text(w);
        main.push_str(ui::notice::alert(Some("binary-warning"), &line).as_str());
    }
    if let Note::Refused(e) = note {
        main.push_str(&refusal(e));
    }
    main.push_str(&summary(agent, s));
    main.push_str(&s.harness.0);
    let mut body = s.harness.1.clone().then(&s.harness.2).then(&others(s));
    let hint = Line::new()
        .text("Checked on Validate and on Save. ")
        .code("version")
        .text(" is written by fleetd.");
    let save = post_path(agent);
    let form = fields::draft(&fields::Draft {
        editor: "toml",
        hint,
        text: &draft.text,
        comment: &draft.comment,
        base,
        next: latest.version + 1,
        save: &save,
        validate: &format!("{save}/validate"),
        valid: if let Note::Valid(v) = note { (*v).into() } else { Validated::Not },
    });
    let heading = if ui::limits::writes() {
        format!("definition.toml (draft of v{base})")
    } else {
        format!("definition.toml (v{base})")
    };
    body.push(&h2(&heading));
    body.push(&form);
    body.push(&diff(s));
    body.push(&versions(agent, &path, s));
    main.push_str(body.as_str());
    main
}

/// The diff to the latest version, a line each, red and green.
fn diff(s: &Sources) -> Html {
    let Some((from, fields, diff)) = &s.diff else { return Html::default() };
    let named = if fields.is_empty() {
        Line::new().markup(&ui::absent())
    } else {
        Line::new().text(&fields.join(", "))
    };
    let lines = diff.lines().map(|line| {
        let mark = match line.as_bytes().first() {
            Some(b'+') => Mark::Add,
            Some(b'-') => Mark::Del,
            _ => Mark::Gray,
        };
        (mark, line)
    });
    h2(&format!("Changes v{from} \u{2192} v{}", s.latest.meta.version))
        .then(&para(None, Look::Hint, &Line::new().text("Fields: ").then(&named)))
        .then(&log::plain("def-diff", "Diff", false, lines))
}

/// The versions (`versions`), newest first, one page of `s.rows`:
/// those before `s.before`, else the newest; each older than the latest
/// with a revert button; the pager under them.
fn versions(agent: &str, path: &str, s: &Sources) -> Html {
    let all: Vec<&VersionMeta> = s.versions.iter().rev().collect();
    let start = s.before.map_or(0, |b| all.iter().position(|v| v.version < b).unwrap_or(all.len()));
    let shown = &all[start..all.len().min(start + s.rows)];
    let table = Table::new(None)
        .stack()
        .col("Ver", Kind::Ident)
        .col("Saved", Kind::Time)
        .col("By", Kind::Ident)
        .col("Comment", Kind::Prose)
        .wide_col("sha256", Kind::Ident);
    // The revert column only when a row has one, and the operator may
    // write: the latest alone has none (`fleetd/auth.md`, "Writes").
    let latest = s.latest.meta.version;
    let revert = ui::limits::writes() && shown.iter().any(|v| v.version != latest);
    let table = if revert { table.col("", Kind::Status) } else { table };
    let rows = table
        .empty("No older versions.")
        .rows(shown.iter().map(|v| version_row(path, s, v)))
        .render();
    let page = page_path(agent);
    let newer = (start > 0).then(|| match start.saturating_sub(s.rows) {
        0 => page.clone(),
        n => format!("{page}?before={}", all[n - 1].version),
    });
    let older = shown
        .last()
        .filter(|_| start + shown.len() < all.len())
        .map(|v| format!("{page}?before={}", v.version));
    let pager = ui::pager(shown.len(), all.len(), "versions", newer.as_deref(), older.as_deref());
    let out = h2("Versions").then(&section(Some("versions"), Show::All, &rows.then(&pager)));
    if !ui::limits::writes() {
        return out;
    }
    let hint = Line::new()
        .text("Revert saves a copy of that version as the next version. Nothing is deleted.");
    out.then(&para(None, Look::Hint, &hint))
}

/// One row of [`versions`]: the version and its marks (latest, running),
/// when and by whom it was saved, its comment, its sha and its revert.
fn version_row(path: &str, s: &Sources, v: &VersionMeta) -> Row {
    let latest = v.version == s.latest.meta.version;
    let marks: Vec<&str> = [(latest, "latest"), (Some(v.version) == s.head.running, "running")]
        .into_iter()
        .filter_map(|(on, mark)| on.then_some(mark))
        .collect();
    let mut ver = Html::text(&format!("v{}", v.version));
    if !marks.is_empty() {
        ver = ver.then(&inline::tone(&format!(" {}", marks.join(", ")), Tone::Gray));
    }
    // Every dashboard time is UTC (the header says so): no zone.
    let saved = timefmt::absolute(v.saved_at, &Zone::utc());
    let button = if latest {
        Value::from("")
    } else {
        let body = Input::hidden("version", v.version).html().then(
            &Button::new("revert").submit().title(&format!("Revert to v{}", v.version)).html(),
        );
        Value::from(fields::post(None, Form::Action, &format!("{path}/revert"), &body))
    };
    Row::new()
        .id(format!("version-{}", v.version))
        .cell(ver)
        .cell(saved.trim_end_matches(" +00:00"))
        .cell(v.saved_by.as_str())
        .cell((!v.comment.is_empty()).then_some(v.comment.as_str()))
        .cell(&v.sha256.hex()[..12])
        .cell(button)
}

/// The other agents (`def-others`): each one's running version, linked
/// to its Harness page, and amber under it the latest where it does not
/// run that; then the link to every agent's definition.
fn others(s: &Sources) -> Html {
    if s.others.is_empty() {
        return Html::default();
    }
    let all = format!("all {} agents\u{2026}", s.others.len() + 1);
    let table = Table::new(Some("def-others"))
        .stack()
        .col("Agent", Kind::Ident)
        .col("Running", Kind::Status)
        .col("Latest", Kind::Prose)
        .rows(s.others.iter().map(|o| other(o, s)));
    // The link to every agent's under the table, not a row of empty cells.
    let every = para(None, Look::Plain, &Line::new().link("/definitions", &all));
    h2("Other agents").then(&table.render()).then(&every)
}

/// One row of [`others`]: amber when the agent does not run its latest.
fn other(o: &Other, s: &Sources) -> Row {
    let latest = o.latest.version;
    let drift = o.running.is_none_or(|r| r < latest);
    let cell = if drift {
        let ago = timefmt::relative(o.latest.saved_at, s.now);
        inline::tone(&format!("v{latest} (saved {ago})"), Tone::Amber)
    } else {
        Html::text(&format!("v{latest}"))
    };
    let a = o.agent.as_str();
    Row::new()
        .id(format!("other-{a}"))
        .state(drift.then_some(RowState::Warn))
        .cell(inline::link(&format!("{}/harness", agent_href(a)), a))
        .cell(o.running.map(|r| format!("v{r}")))
        .cell(cell)
}
