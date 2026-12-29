//! A procedure's versions on its page (`fleetd/dashboard.md`, "Procedures
//! (M10)"), as the definition editor's: newest first in the main column,
//! `dashboard.page_rows` a page (`?before=<version>` pages back), each
//! older than the latest with a revert button; the pager under them. The
//! live updates replace `versions`.

use daffy_core::fleet::procedures::VersionHead;
use daffy_core::timefmt::{self, Zone};

use crate::features::dashboard::ui::block::{Show, h2, section as block};
use crate::features::dashboard::ui::control::{Button, Input};
use crate::features::dashboard::ui::fields::{self, Form as FormLook};
use crate::features::dashboard::ui::inline::{Tone, tone};
use crate::features::dashboard::ui::notice::{Line, Look, para};
use crate::features::dashboard::ui::table::{Row, Table};
use crate::features::dashboard::ui::{self, Html, Kind};

/// One page of `versions` (oldest first, as read) of the procedure at
/// `path`: `rows` of those before `before`, else the newest.
pub(super) fn section(
    path: &str,
    versions: &[VersionHead],
    (before, rows): (Option<u64>, usize),
) -> Html {
    let all: Vec<&VersionHead> = versions.iter().rev().collect();
    let latest = all.first().map_or(0, |v| v.version);
    let start = before.map_or(0, |b| all.iter().position(|v| v.version < b).unwrap_or(all.len()));
    let shown = &all[start..all.len().min(start + rows)];
    let table = Table::new(None)
        .stack()
        .col("Ver", Kind::Ident)
        .col("Saved", Kind::Time)
        .col("By", Kind::Ident)
        .col("Comment", Kind::Prose)
        .wide_col("sha256", Kind::Ident);
    // The revert column only when a row has one, and the operator may
    // write: the latest alone has none (`fleetd/auth.md`, "Writes").
    let revert = ui::limits::writes() && shown.iter().any(|v| v.version != latest);
    let table = if revert { table.col("", Kind::Status) } else { table };
    let table =
        table.empty("No versions.").rows(shown.iter().map(|v| row(path, v, latest))).render();
    let newer = (start > 0).then(|| match start.saturating_sub(rows) {
        0 => path.to_owned(),
        n => format!("{path}?before={}", all[n - 1].version),
    });
    let older = shown
        .last()
        .filter(|_| start + shown.len() < all.len())
        .map(|v| format!("{path}?before={}", v.version));
    let pager = ui::pager(shown.len(), all.len(), "versions", newer.as_deref(), older.as_deref());
    let body = table.then(&pager);
    let out = h2("Versions").then(&block(Some("versions"), Show::All, &body));
    if !ui::limits::writes() {
        return out;
    }
    let hint = Line::new()
        .text("Revert saves a copy of that version as the next version. Nothing is deleted.");
    out.then(&para(None, Look::Hint, &hint))
}

/// One version's row: the version (and `latest`), when and by whom it
/// was saved, its comment, its sha and its revert.
fn row(path: &str, v: &VersionHead, latest: u64) -> Row {
    let mut ver = Html::text(&format!("v{}", v.version));
    let mut button = Html::default();
    if v.version == latest {
        ver = ver.then(&tone(" latest", Tone::Gray));
    } else {
        let revert = Button::new("revert").submit().title(&format!("Revert to v{}", v.version));
        let body = Input::hidden("version", v.version).html().then(&revert.html());
        button = fields::post(None, FormLook::Action, &format!("{path}/revert"), &body);
    }
    // Every dashboard time is UTC (the header says so): no zone.
    let saved = timefmt::absolute(v.saved_at, &Zone::utc());
    Row::new()
        .id(format!("version-{}", v.version))
        .cell(ver)
        .cell(saved.trim_end_matches(" +00:00"))
        .cell(v.saved_by.as_str())
        .cell((!v.comment.is_empty()).then(|| v.comment.clone()))
        .cell(&v.sha256.hex()[..12])
        .cell(button)
}
