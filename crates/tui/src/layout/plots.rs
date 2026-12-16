//! A chart is not tied to the block that carried it over HTTP. Reuse the
//! same data for Overview, the Charts buffer and spare space in a list.
//! Only full panels fit the latter: never steal a row from a record.

use std::collections::BTreeMap;

use super::{Cx, Lay, Surface, View, tidy};
use crate::html::{Element, Node};
use crate::style::{Color, Line, Span, Style, beside, clip, fit, width};

pub const CHARTS: &str = "@charts";
const GRAY: Style = Style::fg(Color::Gray);
const BLUE: Style = Style::fg(Color::Blue);
const CYAN: Style = Style::fg(Color::Cyan);
const GAP: usize = 3;

/// A chart derived only from loaded rows. Never extrapolate an event rate
/// or a backlog from the length of a paginated transcript.
#[derive(Debug, Default)]
pub(super) struct Breakdown {
    counts: BTreeMap<String, u32>,
    backlog: bool,
}

impl Breakdown {
    /// The fleet summary has a numeric Inbox column. The inbox summary
    /// calls it Waiting. A blank count means zero; other missing data is
    /// not evidence of an empty queue.
    pub fn table(&mut self, table: &Element) {
        let Some(header) = table.find(&|e| e.tag == "tr") else { return };
        let Some(agent) = header.elements().position(|e| e.tag == "th" && e.text() == "Agent")
        else {
            return;
        };
        let Some(metric) = header
            .elements()
            .position(|e| e.has_class("num") && matches!(e.text().as_str(), "Inbox" | "Waiting"))
        else {
            return;
        };
        let Some(body) = table.find(&|e| e.tag == "tbody") else { return };
        let mut counts = BTreeMap::new();
        for row in body.elements().filter(|e| e.tag == "tr") {
            let (Some(name), Some(n)) = (row.elements().nth(agent), row.elements().nth(metric))
            else {
                return;
            };
            let text = n.text();
            let Ok(value) =
                (if text.is_empty() { Ok(0) } else { text.replace(',', "").parse::<u32>() })
            else {
                return;
            };
            if counts.insert(name.text(), value).is_some() {
                return;
            }
        }
        if counts.values().any(|n| *n > 0) {
            self.backlog = true;
            self.counts = counts;
        }
    }

    pub fn log(&mut self, log: &Element) {
        if self.backlog {
            return;
        }
        let mut lines = Vec::new();
        log.all(&|e| e.has_class("ln") && e.has("id"), &mut lines);
        for row in lines {
            let mut cells = row.elements();
            if !cells.next().is_some_and(|e| e.has_class("time")) {
                continue;
            }
            if let Some(kind) = cells.nth(1).filter(|e| e.has_class("id")) {
                *self.counts.entry(kind.text()).or_default() += 1;
            }
        }
    }

    pub fn present(&self) -> bool {
        !self.counts.is_empty()
    }

    pub fn plot(&self, cols: usize) -> Vec<Line> {
        let mut ranks: Vec<_> = self.counts.iter().collect();
        ranks.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
        let Some(&(_, &peak)) = ranks.first() else { return Vec::new() };
        let total: u64 = self.counts.values().copied().map(u64::from).sum();
        let title = if self.backlog {
            format!("Inbox by agent · {total} waiting")
        } else {
            format!("Events by kind · {total} loaded")
        };
        let label =
            ranks.iter().take(8).map(|(k, _)| k.chars().count()).max().unwrap_or(0).min(cols / 2);
        let axis = peak.to_string().len();
        let bar = cols.saturating_sub(label + axis + 3).clamp(1, 56);
        let mut out = vec![clip(vec![Span::new(title, Style::default().bold())], cols)];
        for (kind, &count) in ranks.into_iter().take(8) {
            let mut line = fit(vec![Span::plain(kind)], label, false);
            let filled = (count as usize * bar).div_ceil(peak as usize);
            line.push(Span::new(format!("  {}", "█".repeat(filled)), CYAN));
            line.push(Span::new("·".repeat(bar - filled), GRAY));
            line.push(Span::plain(format!(" {count:>axis$}")));
            out.push(line);
        }
        out
    }
}

/// Render both widths once per page update, not on cursor movement.
#[derive(Debug, Default)]
pub struct Shelf {
    columns: usize,
    width: usize,
    panels: Vec<(Vec<Line>, Vec<Line>)>,
}

impl Shelf {
    pub(super) fn new(
        figures: &[(&Element, Cx)],
        breakdown: &Breakdown,
        list: usize,
        detail: usize,
    ) -> Self {
        let columns = if list >= 74 && figures.len() > 1 { 2 } else { 1 };
        let width = (list - GAP * (columns - 1)) / columns;
        let mut panels = Vec::new();
        let view = View::default();
        let mut lay =
            Lay { view: &view, focus: Vec::new(), surface: Surface::Terminal(&[]), hint: 0 };
        for (el, cx) in figures {
            let mut draw = |w| {
                if w == 0 {
                    return Vec::new();
                }
                let nodes = el
                    .children
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| !matches!(n, Node::Element(e) if e.tag == "details"));
                let mut cx = cx.at(w);
                cx.mini = false;
                let mut lines = lay.flow(nodes, &cx);
                for span in lines.iter_mut().flatten() {
                    span.focus = None;
                }
                lines
            };
            panels.push((draw(width), draw(detail)));
        }
        if breakdown.present() {
            panels.push((breakdown.plot(width), breakdown.plot(detail)));
        }
        Self { columns, width, panels }
    }

    /// Fill list space first. The inspector can show a chart that didn't
    /// fit there, but never a duplicate or a clipped half-plot.
    pub fn fit(&self, left: usize, right: usize) -> (Vec<Line>, Vec<Line>) {
        if self.panels.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let mut lanes = vec![(self.width, Vec::new()); self.columns];
        let mut side = Vec::new();
        for (main, detail) in &self.panels {
            let Some((_, lane)) = lanes.iter_mut().min_by_key(|(_, l)| l.len()) else { break };
            if main.len() + lane.len() + 2 <= left && !main.is_empty() {
                lane.extend_from_slice(main);
                lane.push(Line::new());
            } else if detail.len() + side.len() + 2 <= right && !detail.is_empty() {
                side.extend_from_slice(detail);
                side.push(Line::new());
            }
        }
        let header = |mut lines: Vec<Line>| {
            if !lines.is_empty() {
                lines.insert(0, vec![Span::new("C ", BLUE.bold()), Span::new("Charts", GRAY)]);
                lines.insert(0, Line::new());
            }
            lines
        };
        let main =
            if lanes.iter().all(|(_, l)| l.is_empty()) { Vec::new() } else { beside(lanes, GAP) };
        (header(main), header(side))
    }
}

/// The complete deck retains its table disclosures and original element
/// keys. Promote miniatures to full plots instead of scaling terminal text.
pub(super) fn deck(
    view: &View,
    figures: &[(&Element, Cx)],
    breakdown: &Breakdown,
    cols: usize,
    height: usize,
) -> super::Layout {
    let draw = |rows| {
        super::compose(view, Surface::Deck(rows), |lay| {
            let mut lines = lay.packed(figures, cols, 60);
            if breakdown.present() {
                lines.push(Line::new());
                lines.extend(breakdown.plot(cols));
            }
            tidy(lines)
        })
    };
    // Never trade off a chart for more resolution. Enlarge only when the
    // entire deck, including legends and expanded tables, fits the screen.
    let mut deck = draw(super::grid::PLOT);
    let scalable = figures
        .iter()
        .any(|(fig, _)| fig.find(&|e| e.class_of(&["line", "vbars", "scat"]).is_some()).is_some());
    if scalable && deck.lines.len() + 4 <= height {
        for rows in [12, 16] {
            let larger = draw(rows);
            if larger.lines.len() > height {
                break;
            }
            deck = larger;
        }
    }
    deck
}

/// Use an explicit dashboard percentage only; never infer a denominator
/// from adjacent fields. Keep the precise value next to the instrument.
pub(super) fn gauge(text: &str, line: &mut Line, cols: usize) {
    let Some((before, after)) = text.split_once('%') else { return };
    if after.contains('%') {
        return;
    }
    let value = before.rsplit_once('(').map_or(before, |(_, n)| n).trim();
    let Ok(n) = value.parse::<usize>() else { return };
    let room = cols.saturating_sub(width(line) + 2).min(16);
    if n > 100 || room < 6 {
        return;
    }
    let filled = (n * room + 50) / 100;
    line.push(Span::plain("  "));
    line.push(Span::new("█".repeat(filled), CYAN));
    line.push(Span::new("░".repeat(room - filled), GRAY));
}
