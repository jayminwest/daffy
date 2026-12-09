//! A procedure's trigger URL tokens on its page (`fleetd/dashboard.md`,
//! "Procedures (M10)"): what `daffy proc token ls` prints, by name. fleetd
//! keeps only each token's sha256 and its prefix (`fleetd/procedures.md`,
//! "Trigger URL"), so the page can show no secret: a token is named by its
//! prefix. Read only: `daffy proc token add|rm` adds and revokes them.

use daffy_core::Timestamp;
use daffy_core::fleet::FleetDb;
use daffy_core::fleet::procedures::hook::{self, TokenRow};

use crate::features::dashboard::lists::when_html;
use crate::features::dashboard::ui::block::h2;
use crate::features::dashboard::ui::inline::{Tone, tone};
use crate::features::dashboard::ui::notice::{self, Line};
use crate::features::dashboard::ui::table::{Row, Table};
use crate::features::dashboard::ui::{Html, Kind};

/// The tokens of procedure `name` (`proc-tokens`), oldest first: prefix,
/// created, by, and live or revoked; then how to add or revoke one.
/// Nothing without the tokens' table.
pub(super) fn section(db: &FleetDb, name: &str, now: Timestamp) -> Html {
    let Ok(tokens) = hook::tokens(db.db(), name) else { return Html::default() };
    let rows = tokens.iter().map(|t| row(t, now));
    let table = Table::new(Some("proc-tokens"))
        .col("Token", Kind::Code)
        .col("Created", Kind::Time)
        .wide_col("By", Kind::Ident)
        .col("State", Kind::Status)
        .empty("No tokens: the trigger URL refuses every request.")
        .rows(rows)
        .render();
    let line = Line::new()
        .text("Names only: fleetd keeps a token's sha256 and its prefix. Add one with ")
        .code(&format!("daffy proc token add {name}"))
        .text(", revoke one with ")
        .code(&format!("daffy proc token rm {name}"))
        .text(" and its prefix.");
    h2("Trigger tokens").then(&table).then(&notice::status(None, &line))
}

/// One token's row: a revoked one's state red, with when and by whom.
fn row(t: &TokenRow, now: Timestamp) -> Row {
    let state = match &t.revoked_at {
        Some(at) => {
            let by = t.revoked_by.as_deref().map(|b| format!(" by {b}")).unwrap_or_default();
            tone("revoked ", Tone::Red).then(&when_html(*at, now)).then(&Html::text(&by))
        }
        None => tone("live", Tone::Green),
    };
    Row::new()
        .cell(format!("{}\u{2026}", t.prefix))
        .cell(when_html(t.created_at, now))
        .cell(t.created_by.as_str())
        .cell(state)
}
