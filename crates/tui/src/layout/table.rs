//! The data table and the heatmap. A table's columns take the width of
//! their longest value; when the table is wider than the page, the columns
//! of prose and code give way first and wrap. On a narrow page a table of
//! class `stack` shows each row as a block, as on a phone
//! (`fleetd/dashboard-design.md`, "Tables").

use super::{Cx, Lay, is_block};
use crate::chart;
use crate::html::{Element, Node};
use crate::style::{Color, Line, Span, Style, beside, fit, indent, width};

/// The space between two columns.
const GAP: usize = 2;
/// The narrowest a column of prose or code gets before the others give way.
const PROSE_MIN: usize = 16;
/// The longest word a column keeps whole when the table is too wide.
const WORD_MAX: usize = 20;

struct Cell<'a> {
    el: &'a Element,
    cx: Cx,
    /// The columns it spans.
    span: usize,
}

struct Row<'a> {
    el: &'a Element,
    head: bool,
    cells: Vec<Cell<'a>>,
}

impl Cell<'_> {
    /// Whether its text may wrap: prose, code, or blocks of its own.
    fn wraps(&self) -> bool {
        self.el.class_of(&["prose", "code"]).is_some() || self.el.elements().any(is_block)
    }

    /// The width it takes unwrapped: its longest line, and its controls.
    fn natural(&self) -> usize {
        let text = self.el.text();
        let longest = text.lines().map(|l| l.trim().chars().count()).max().unwrap_or(0);
        let mut controls = Vec::new();
        self.el.all(&|e| e.tag == "input" && e.attr("type") != Some("hidden"), &mut controls);
        let size = |i: &&Element| match i.attr("type") {
            Some("checkbox") => 3,
            _ => i.attr("size").and_then(|s| s.parse().ok()).unwrap_or(20_usize) + 3,
        };
        let inputs: usize = controls.iter().map(size).sum();
        let mut buttons = Vec::new();
        self.el.all(&|e| e.tag == "button", &mut buttons);
        longest + inputs + buttons.len() * 5
    }

    /// The least width that breaks none of its words: its controls stay
    /// whole, and a word longer than `WORD_MAX` is broken.
    fn least(&self) -> usize {
        let natural = self.natural();
        let text = self.el.text();
        let word = text.split_whitespace().map(|w| w.chars().count()).max().unwrap_or(0);
        if self.wraps() {
            natural.min(PROSE_MIN)
        } else if self.el.find(&|e| matches!(e.tag.as_str(), "input" | "button")).is_some() {
            natural
        } else {
            word.min(WORD_MAX)
        }
    }
}

/// The mark beside a row or a log line of class `bad` or `warn`.
pub(super) fn mark(el: &Element) -> Span {
    match el.class_of(&["bad", "warn"]) {
        Some("bad") => Span::new("▌", Style::fg(Color::Red)),
        Some(_) => Span::new("▌", Style::fg(Color::Yellow)),
        None => Span::plain(" "),
    }
}

/// Column widths that fit `avail`: the natural ones; then less in the
/// columns of prose and code, widest first and alike; then less in the
/// widest column that can wrap at a space, down to its longest word, so a
/// column of short values keeps its one line; then less in every wide
/// column, its words broken.
fn widths(natural: &[usize], least: &[usize], wraps: &[bool], avail: usize) -> Vec<usize> {
    let mut w: Vec<usize> = natural.iter().map(|n| (*n).clamp(1, avail.max(1))).collect();
    let gaps = GAP * w.len().saturating_sub(1);
    loop {
        let total: usize = w.iter().sum::<usize>() + gaps;
        if total <= avail {
            return w;
        }
        let widest =
            |keep: &dyn Fn(usize) -> bool| (0..w.len()).filter(|i| keep(*i)).max_by_key(|i| w[*i]);
        // Prose and code give way first, then the widest column that can
        // wrap at a space, then every wide column with its words broken.
        let pick = widest(&|i| wraps[i] && w[i] > least[i])
            .map(|i| (i, least[i], true))
            .or_else(|| widest(&|i| w[i] > least[i]).map(|i| (i, least[i], false)))
            .or_else(|| widest(&|i| w[i] > 4).map(|i| (i, 4, true)));
        let Some((i, floor, alike)) = pick else { return w };
        // The excess at once, but not below the next widest of the columns
        // that give way alike: they narrow together, and one that wraps at
        // a space gives way on its own.
        let next = if alike {
            (0..w.len()).filter(|j| *j != i && wraps[*j] == wraps[i]).map(|j| w[j]).max()
        } else {
            None
        };
        let level = next.unwrap_or(0).saturating_sub(1);
        w[i] = w[i].saturating_sub(total - avail).max(floor).max(level).min(w[i] - 1);
    }
}

impl Lay<'_> {
    pub(super) fn table(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        if el.has_class("heat") {
            return self.heat(el, cx);
        }
        let mut rows = Vec::new();
        self.rows(el, cx, false, &mut rows);
        let marked = rows.iter().any(|r| r.el.class_of(&["bad", "warn"]).is_some());
        let room = cx.width.saturating_sub(usize::from(marked));
        let cols = measure(&rows);
        // A table that stacks does so on a phone, and wherever its columns
        // do not fit with their words whole.
        let least = cols.least.iter().sum::<usize>() + GAP * cols.least.len().saturating_sub(1);
        let mut out = if el.has_class("stack") && (!self.wide() || least > room) {
            self.stacked(&rows, room)
        } else {
            self.columns(&rows, &widths(&cols.natural, &cols.least, &cols.wraps, room))
        };
        if marked {
            for (lines, row) in &mut out {
                let m = mark(row);
                *lines = indent(std::mem::take(lines), &m, &m);
            }
        }
        out.into_iter().flat_map(|(lines, _)| lines).collect()
    }

    /// The rows of a table, a `thead`'s as heads.
    fn rows<'a>(&self, el: &'a Element, cx: &Cx, head: bool, out: &mut Vec<Row<'a>>) {
        for (i, node) in el.children.iter().enumerate() {
            let Node::Element(e) = node else { continue };
            let c = cx.child(e, i);
            if e.tag != "tr" {
                self.rows(e, &c, head || e.tag == "thead", out);
                continue;
            }
            let cells = e
                .children
                .iter()
                .enumerate()
                .filter_map(|(j, n)| match n {
                    Node::Element(cell) if !self.hidden(cell) => Some(Cell {
                        el: cell,
                        cx: c.child(cell, j),
                        span: cell.attr("colspan").and_then(|s| s.parse().ok()).unwrap_or(1),
                    }),
                    _ => None,
                })
                .collect();
            out.push(Row { el: e, head, cells });
        }
    }

    /// The rows in columns `w` wide; each row's lines with its `tr`.
    fn columns<'a>(&mut self, rows: &[Row<'a>], w: &[usize]) -> Vec<(Vec<Line>, &'a Element)> {
        let count = w.len();
        let mut out = Vec::new();
        let mut ruled = false;
        for row in rows {
            if !row.head && !ruled && !out.is_empty() {
                let total = w.iter().sum::<usize>() + GAP * w.len().saturating_sub(1);
                out.push((
                    vec![vec![Span::new("─".repeat(total), Style::fg(Color::Gray))]],
                    row.el,
                ));
            }
            ruled |= !row.head;
            let mut at = 0;
            let mut cols = Vec::new();
            for cell in &row.cells {
                let end = (at + cell.span).min(count);
                let wide =
                    w[at.min(end)..end].iter().sum::<usize>() + GAP * (end - at).saturating_sub(1);
                at = end;
                let mut lines = self.blocks(&cell.el.children, &cell.cx.at(wide));
                if cell.el.has_class("num") {
                    lines = lines.into_iter().map(|l| fit(l, wide, true)).collect();
                }
                cols.push((wide.max(1), lines));
            }
            out.push((beside(cols, GAP), row.el));
        }
        out
    }

    /// Each row as a block: the short values in one line, each with its
    /// column's name, the prose and code under them.
    fn stacked<'a>(&mut self, rows: &[Row<'a>], room: usize) -> Vec<(Vec<Line>, &'a Element)> {
        let gray = Style::fg(Color::Gray);
        let mut out = Vec::new();
        for row in rows.iter().filter(|r| !r.head) {
            let mut short = Line::new();
            let mut lines = Vec::new();
            for cell in &row.cells {
                let head = cell
                    .el
                    .attr("data-head")
                    .filter(|h| !h.is_empty() && h.chars().count() < room / 2);
                let label = head.map_or(0, |h| h.chars().count() + 1);
                let mut got = self.blocks(&cell.el.children, &cell.cx.at(room - label));
                if let Some(head) = head.filter(|_| !got.is_empty()) {
                    let (first, rest) =
                        (Span::new(format!("{head} "), gray), Span::plain(" ".repeat(label)));
                    got = indent(got, &first, &rest);
                }
                let one = got.len() == 1 && width(&short) + width(&got[0]) + GAP <= room;
                if one && !cell.wraps() {
                    if !short.is_empty() {
                        short.push(Span::plain("  "));
                    }
                    short.extend(got.remove(0));
                } else {
                    lines.extend(got);
                }
            }
            if !short.is_empty() {
                lines.insert(0, short);
            }
            lines.push(Line::new());
            out.push((lines, row.el));
        }
        out
    }

    /// The heatmap: a row a label, a cell a shade of its step.
    fn heat(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        let mut rows = Vec::new();
        self.rows(el, cx, false, &mut rows);
        let label_of = |r: &Row<'_>| r.cells.first().map(|c| c.el.text().trim().chars().count());
        let label = rows.iter().filter(|r| !r.head).filter_map(label_of).max().unwrap_or(0);
        let label = label.min(24).min((cx.width / 3).max(8));
        let all = rows.iter().map(|r| r.cells.iter().filter(|c| c.el.tag == "td").count()).max();
        let all = all.unwrap_or(0);
        let cell = if label + 1 + all * 2 <= cx.width { 2 } else { 1 };
        // A page too narrow for every day shows the newest.
        let days = all.min(cx.width.saturating_sub(label + 1) / cell);
        let skip = all - days;
        let mut out = Vec::new();
        for row in &rows {
            let Some((first, rest)) = row.cells.split_first() else { continue };
            let mut line = if row.head {
                vec![Span::plain(" ".repeat(label))]
            } else {
                let lines = self.blocks(&first.el.children, &first.cx.at(label.max(1)));
                fit(lines.into_iter().next().unwrap_or_default(), label, false)
            };
            line.push(Span::plain(" "));
            if row.head {
                line.push(Span::new(axis(rest, skip, cell, days * cell), Style::fg(Color::Gray)));
            } else {
                let steps = rest.iter().filter_map(|c| c.el.classes().find(|k| k.starts_with('h')));
                line.extend(steps.skip(skip).map(|step| chart::shade(step, cell)));
            }
            out.push(line);
        }
        out
    }
}

/// What the columns of a table need.
struct Columns {
    natural: Vec<usize>,
    least: Vec<usize>,
    wraps: Vec<bool>,
}

fn measure(rows: &[Row<'_>]) -> Columns {
    let count = rows.iter().map(|r| r.cells.iter().map(|c| c.span).sum()).max().unwrap_or(0);
    let mut cols =
        Columns { natural: vec![1; count], least: vec![1; count], wraps: vec![false; count] };
    for row in rows {
        let mut at = 0;
        for cell in &row.cells {
            if cell.span == 1 && at < count {
                cols.natural[at] = cols.natural[at].max(cell.natural());
                cols.least[at] = cols.least[at].max(cell.least());
                cols.wraps[at] |= cell.wraps();
            }
            at += cell.span;
        }
    }
    cols
}

/// The labels of a heatmap's head from cell `skip` on, each over the first
/// of the cells it spans, where the one before it leaves room.
fn axis(heads: &[Cell<'_>], skip: usize, cell: usize, total: usize) -> String {
    let mut row: Vec<char> = vec![' '; total];
    let mut at = 0_usize;
    let mut free = 0;
    for head in heads {
        let text = head.el.text();
        let text = text.trim();
        let (start, len) = (at.saturating_sub(skip) * cell, text.chars().count());
        if !text.is_empty() && at >= skip && start >= free && start + len <= total {
            for (i, c) in text.chars().enumerate() {
                row[start + i] = c;
            }
            free = start + len + 1;
        }
        at += head.span;
    }
    row.into_iter().collect::<String>().trim_end().to_owned()
}

/// A line of labels under a plot `total` columns wide: label `k` of `n`
/// starts at `k / n` of the width, where the one before it leaves room.
pub(super) fn spread(labels: &[String], total: usize) -> String {
    let mut row: Vec<char> = vec![' '; total];
    let mut free = 0;
    for (k, text) in labels.iter().enumerate() {
        let (start, len) = (k * total / labels.len().max(1), text.chars().count());
        if !text.is_empty() && start >= free && start + len <= total {
            for (i, c) in text.chars().enumerate() {
                row[start + i] = c;
            }
            free = start + len + 1;
        }
    }
    row.into_iter().collect::<String>().trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::{GAP, widths};

    /// The columns of `/`'s agents table at 120 columns: the short cells
    /// keep their one line and the long cost gives way.
    #[test]
    fn a_short_cell_keeps_its_line_while_a_long_one_gives_way() {
        let natural = [3, 5, 6, 11, 13, 3, 3, 14, 3, 5, 11, 20, 5, 6];
        let least = [3, 5, 6, 11, 6, 3, 3, 14, 3, 5, 5, 6, 5, 6];
        let w = widths(&natural, &least, &[false; 14], 120);
        assert_eq!(w[4], 13, "the Def column keeps its line: {w:?}");
        assert_eq!(w[11], 6, "the cost column gives way: {w:?}");
        assert_eq!(w.iter().sum::<usize>() + GAP * 13, 120, "{w:?}");
    }
}
