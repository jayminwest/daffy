//! The Context page's charts (`fleetd/dashboard.md`, "Charts"): the
//! request now, its bytes by part (the "Request now" table's) with a meter
//! of its tokens to `compact_at` and one to the model's maximum, and the
//! request bytes of each model step with a rule at each compaction (the
//! line the Overview's Context cell draws small, invariant 14).

use daffy_core::control::ErrorBody;
use daffy_core::fleet::dashboard::ContextView;
use daffy_core::fleet::dashboard::charts::{self, RequestBytes};
use rusqlite::Connection;

use super::super::ui::Html;
use super::super::ui::chart::parts::Segments;
use super::super::ui::chart::xy::Line;
use super::super::ui::chart::{Ent, Family, Frame, Unit, num, row};
use super::{Ranged, sqlite};

/// The page's chart row, from the replica `replica` and its view `v`.
pub(in crate::features::dashboard) fn rows(
    replica: &Connection,
    v: &ContextView,
    r: &Ranged,
) -> Result<Vec<Html>, ErrorBody> {
    let bytes = charts::request_bytes(replica, r.window).map_err(sqlite)?;
    let line = request_line(Frame::new("Request bytes per model step").detail(), &bytes);
    Ok(vec![row(&[now(v), line])])
}

/// "Request now, bytes": the parts of the "Request now" table (so no
/// detail table), and the tokens against the two limits. A line of its own
/// (span 12): its bar and meters are short, so beside a plot that grows it
/// would stand half empty.
fn now(v: &ContextView) -> Html {
    v.parts
        .iter()
        .fold(Segments::new(Frame::new("Request now, bytes").span(12), Unit::Bytes), |s, p| {
            s.part(&p.name, Ent::Of(Family::Part), num(p.bytes))
        })
        .meter("tokens to compact_at", num(v.tokens), num(v.compact_at), Unit::Count)
        .meter("tokens to the model's maximum", num(v.tokens), num(v.max_tokens), Unit::Count)
        .render()
}

/// The request bytes of each model step in `frame`, a rule before the
/// first step after each compaction.
pub(super) fn request_line(frame: Frame, b: &RequestBytes) -> Html {
    let line = b.steps.iter().fold(Line::new(frame, Unit::Bytes), |l, st| {
        l.point(&format!("step {}", st.step_id), num(st.bytes))
    });
    b.compactions
        .iter()
        .fold(line, |l, (seq, _)| {
            let i = b.steps.iter().position(|st| st.seq > *seq).unwrap_or(b.steps.len());
            l.rule(i, &format!("compaction {seq}"))
        })
        .render()
}
