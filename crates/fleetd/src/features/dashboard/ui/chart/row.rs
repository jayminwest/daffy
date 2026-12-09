//! The chart row (`fleetd/dashboard-design.md`, "Layouts", chart row):
//! the figures of a row on twelve columns, each its span, packed into
//! full lines so that no figure stands alone beside empty columns.

use crate::features::dashboard::ui::Html;

/// A chart row: the figures side by side on twelve columns, each its
/// span; a chart not drawn is left out, and a row of none is nothing. The
/// spans are packed into lines of twelve and the last figure of a short
/// line widened to fill it, so no figure stands beside empty columns (a
/// row of one figure spans 12).
pub(in crate::features::dashboard) fn row(figures: &[Html]) -> Html {
    let drawn: Vec<&str> = figures.iter().filter(|f| !f.is_empty()).map(Html::as_str).collect();
    if drawn.is_empty() {
        return Html::default();
    }
    let spans = fill(&drawn.iter().map(|f| span_of(f)).collect::<Vec<_>>());
    let mut out = String::from("<div class=\"row\">\n");
    for (f, n) in drawn.into_iter().zip(spans) {
        match span_of(f) {
            Some(was) if was != n => {
                out.push_str(&f.replacen(&span_attr(was), &span_attr(n), 1));
            }
            _ => out.push_str(f),
        }
    }
    out.push_str("</div>\n");
    Html::trusted(out)
}

/// The columns of a row.
const ROW: u8 = 12;

/// ` data-span="n"`: how [`Frame`] writes a figure's span.
fn span_attr(n: u8) -> String {
    format!(" data-span=\"{n}\"")
}

/// The span a figure's opening tag gives, if any.
fn span_of(figure: &str) -> Option<u8> {
    let head = &figure[..figure.find('>')?];
    let rest = &head[head.find(" data-span=\"")? + 12..];
    rest[..rest.find('"')?].parse().ok()
}

/// The spans packed into lines of twelve, the last of each short line
/// widened to fill it. A figure with no span keeps none.
fn fill(spans: &[Option<u8>]) -> Vec<u8> {
    let mut out: Vec<u8> = spans.iter().map(|s| s.unwrap_or(0)).collect();
    let mut used = 0;
    let mut last: Option<usize> = None;
    for (i, s) in spans.iter().enumerate() {
        let Some(s) = *s else { continue };
        if used + s > ROW {
            if let Some(l) = last {
                out[l] += ROW - used;
            }
            used = 0;
        }
        used += s;
        last = Some(i);
    }
    if let Some(l) = last {
        out[l] += ROW.saturating_sub(used);
    }
    out
}
