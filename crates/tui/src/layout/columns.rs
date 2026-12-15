//! Fit a list by information, not source order. A constant or empty column
//! yields to an identity, a changing value, a fault or a real plot. Keep
//! the chosen columns in their original order and all fields in Inspect.

use super::{Kind, Layout, hint};
use crate::html::Element;
use crate::style::{Color, Line, Span, Style, clip, fit, width};

#[derive(Debug)]
struct Column {
    at: usize,
    rank: usize,
    min: usize,
    max: usize,
    size: usize,
    numeric: bool,
    spark: bool,
}

pub(super) struct Columns(Vec<Column>);

/// Decorate shortcuts quietly in the list. Their focus IDs and letters
/// are identical to the full [labels] in the inspector.
fn compact(line: &mut Line, layout: &Layout) {
    for span in line {
        let Some(i) = span.focus else { continue };
        span.style.underline = false;
        let code = hint::label(i, layout.hint);
        if span.text == format!("[{code}]") {
            span.text = format!("{code} ");
            span.style = Style::fg(Color::Gray);
        } else if layout.focus[i].kind == Kind::Check {
            let on = span.text == "[x]";
            span.text = if on { "×" } else { "·" }.into();
            span.style = Style::fg(if on { Color::Yellow } else { Color::Gray });
        }
    }
}

/// Two samples per cell, four levels per sample. The gaps between dots
/// keep consecutive rows from merging into a single block of bars.
fn sparkline(svg: &Element, cols: usize) -> Line {
    const LEFT: [u8; 5] = [0, 64, 68, 70, 71];
    const RIGHT: [u8; 5] = [0, 128, 160, 176, 184];
    let pixels = crate::chart::columns(svg, cols * 2, 1).pop().unwrap_or_default();
    let heights: Vec<_> = crate::style::plain(&pixels)
        .chars()
        .map(|ch| if ('▁'..='█').contains(&ch) { (ch as usize - 0x2580).div_ceil(2) } else { 0 })
        .collect();
    let plot: String = heights
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let bits = LEFT[pair[0]] | RIGHT[pair[1]];
            char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' ')
        })
        .collect();
    vec![Span::new(plot, Style::fg(Color::Cyan))]
}

fn classify(header: Option<&Element>, layout: &Layout, data: &[Vec<Line>], at: usize) -> Column {
    let cells = || data.iter().filter_map(|r| r.get(at));
    let title = header.map_or(0, |h| h.text().chars().count());
    let longest = cells().map(|l| width(l)).max().unwrap_or(0);
    let numeric = header.is_some_and(|e| e.has_class("num"));
    let status = header.is_some_and(|e| e.has_class("st"));
    let wide = header.is_some_and(|e| e.has_class("wide"));
    let spark = layout.records.iter().any(|r| r.values.get(at).is_some_and(|v| v.plot.is_some()));
    let hot = cells().flatten().any(|s| s.style.fg == Color::Red && !s.text.is_empty());
    let action = cells().flatten().find_map(|s| s.focus).map(|i| layout.focus[i].kind);
    let first = layout.records.first().and_then(|r| r.values.get(at));
    let varies = layout.records.iter().any(|r| r.values.get(at) != first);
    let rank = match action {
        Some(Kind::Link) => 100,
        Some(Kind::Check | Kind::Button | Kind::Text) => 85,
        _ if hot => 90,
        _ if spark => 80,
        _ if !varies && first.is_none_or(|v| matches!(v.source.as_str(), "" | "-" | "—")) => 0,
        _ if status => 76,
        _ if at == 0 => 72,
        _ if varies && numeric && !wide => 68,
        _ if varies && !wide => 62,
        _ if varies => 50,
        _ => 20,
    };
    let whole = hot || header.is_some_and(|h| h.has_class("time"));
    let (min, max) = limits(title, longest, numeric, whole, spark, action);
    Column { at, rank, min, max, size: 0, numeric, spark }
}

/// Keep short fault codes, timestamps and numbers whole. Truncate long
/// names before squeezing the plot below ten columns.
fn limits(
    title: usize,
    longest: usize,
    numeric: bool,
    whole: bool,
    spark: bool,
    action: Option<Kind>,
) -> (usize, usize) {
    let cap = if numeric {
        12
    } else if spark {
        18
    } else {
        32
    };
    let max = longest.max(title).min(cap).max(1);
    let floor = if numeric || whole {
        max.min(20)
    } else if spark {
        10
    } else if action == Some(Kind::Link) {
        13
    } else if max <= 12 {
        max
    } else {
        9
    };
    (max.min(floor.max(title.min(14))), max)
}

impl Columns {
    pub(super) fn fit(
        headers: &[&Element],
        layout: &Layout,
        data: &mut [Vec<Line>],
        room: usize,
    ) -> Self {
        for line in data.iter_mut().flatten() {
            compact(line, layout);
        }
        let count = data.iter().map(Vec::len).max().unwrap_or(0);
        let mut cols: Vec<_> =
            (0..count).map(|at| classify(headers.get(at).copied(), layout, data, at)).collect();
        // One-column text logs can use every remaining cell.
        if let [col] = &mut cols[..] {
            col.max = room;
        }
        if cols.iter().any(|c| c.rank > 0) {
            cols.retain(|c| c.rank > 0);
        }
        cols.sort_by_key(|c| std::cmp::Reverse(c.rank));
        let mut left = room + 2;
        for c in &mut cols {
            if left >= c.min + 2 || left == room + 2 {
                c.size = c.min.min(left.saturating_sub(2));
                left -= c.size + 2;
            }
        }
        cols.retain(|c| c.size > 0);
        while left > 0 {
            let mut changed = false;
            for c in &mut cols {
                if c.size < c.max && left > 0 {
                    c.size += 1;
                    left -= 1;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        cols.sort_by_key(|c| c.at);
        Self(cols)
    }

    pub(super) fn line(&self, mark: Span, fields: &[Line], row: Option<&Element>) -> Line {
        let mut out = vec![mark];
        for (i, c) in self.0.iter().enumerate() {
            if i > 0 {
                out.push(Span::plain("  "));
            }
            let mut line = fields.get(c.at).cloned().unwrap_or_default();
            if c.spark
                && let Some(svg) = row
                    .and_then(|e| e.elements().nth(c.at))
                    .and_then(|cell| cell.find(&|e| e.has_class("spark")))
            {
                line = sparkline(svg, c.size);
            }
            if width(&line) == 0 && row.is_some() && c.numeric {
                line.push(Span::new("·", Style::fg(Color::Gray)));
            }
            if width(&line) > c.size {
                out.extend(clip(line, c.size - 1));
                out.push(Span::new("…", Style::fg(Color::Gray)));
            } else {
                out.extend(fit(line, c.size, c.numeric));
            }
        }
        out
    }
}
