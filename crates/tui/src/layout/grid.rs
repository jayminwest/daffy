//! What stands side by side on a wide page and one under the other on a
//! narrow one: the stat tiles, a row of charts, the cells of an overview,
//! two panes. Also the plots with their axes, and the log's lines, whose
//! parts stand in columns.

use std::iter::once;

use super::table::{mark, spread};
use super::{Cx, Lay, WIDE};
use crate::chart;
use crate::html::{Element, Node};
use crate::style::{Color, Line, Span, Style, beside, clip, fit, indent};

/// The narrowest tile and cell.
const TILE: usize = 28;
const CELL: usize = 60;
/// The rows of a plot, and of a small one (`.mini`).
pub(super) const PLOT: usize = 8;
const MINI: usize = 4;

/// The text of the children of `el` with class `class`'s spans.
fn labels(el: &Element, class: &str) -> Vec<String> {
    let axis = el.elements().find(|e| e.has_class(class));
    axis.map(|a| a.elements().map(|s| s.text().trim().to_owned()).collect()).unwrap_or_default()
}

impl Lay<'_> {
    /// The visible child elements of `el`, each with its context.
    pub(super) fn items<'a>(&self, el: &'a Element, cx: &Cx) -> Vec<(&'a Element, Cx)> {
        let each = el.children.iter().enumerate().filter_map(|(i, n)| match n {
            Node::Element(e) if !self.hidden(e) => Some((e, cx.child(e, i))),
            _ => None,
        });
        each.collect()
    }

    /// `items` in rows of `per` columns of equal width.
    fn across(&mut self, items: &[(&Element, Cx)], per: usize, cx: &Cx) -> Vec<Line> {
        let per = per.clamp(1, items.len().max(1));
        let w = (cx.width.saturating_sub(2 * (per - 1)) / per).max(1);
        let mut out = Vec::new();
        for row in items.chunks(per) {
            let cols = row.iter().map(|(el, c)| (w, self.block(el, &c.at(w)))).collect();
            out.extend(beside(cols, 2));
            out.push(Line::new());
        }
        out
    }

    pub(super) fn tiles(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        let items = self.items(el, cx);
        if self.terminal() {
            return self.tile_grid(&items, cx.width);
        }
        self.across(&items, cx.width / TILE, cx)
    }

    /// A stat tile: its label, its value and its note each on a line.
    pub(super) fn tile(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        // The tile's value is its meter's: the meter does not say it again.
        let cx = &Cx { mini: true, ..cx.clone() };
        let mut out = Vec::new();
        let mut stat = true;
        for (i, node) in el.children.iter().enumerate() {
            match node {
                Node::Element(e) if stat && e.tag == "div" => {
                    stat = false;
                    let c = cx.child(e, i);
                    for part in e.children.iter().enumerate() {
                        out.extend(self.flow(once(part), &c));
                    }
                }
                _ => out.extend(self.flow(once((i, node)), cx)),
            }
        }
        out
    }

    pub(super) fn cells(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        let items = self.items(el, cx);
        if self.terminal() {
            return self.packed(&items, cx.width, 36);
        }
        self.across(&items, cx.width / CELL, cx)
    }

    /// A row of charts: twelve columns, a chart its `data-span` of them.
    pub(super) fn row(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        if !self.wide() {
            return self.blocks(&el.children, cx);
        }
        let span = |fig: &Element| {
            if fig.find(&|e| e.has_class("heat")).is_some() {
                12
            } else if cx.width < WIDE * 3 / 2 {
                6
            } else {
                fig.attr("data-span").and_then(|s| s.parse().ok()).unwrap_or(6_usize).clamp(1, 12)
            }
        };
        let mut out = Vec::new();
        let mut cols: Vec<(usize, Vec<Line>)> = Vec::new();
        let mut used = 0;
        for (fig, c) in self.items(el, cx) {
            let n = span(fig);
            if used + n > 12 {
                out.extend(beside(std::mem::take(&mut cols), 2));
                out.push(Line::new());
                used = 0;
            }
            used += n;
            let w = ((cx.width + 2) * n / 12).saturating_sub(2).max(10);
            cols.push((w, self.block(fig, &c.at(w))));
        }
        out.extend(beside(cols, 2));
        out.push(Line::new());
        out
    }

    /// Two panes: side by side from 120 columns, the fixed one a third.
    pub(super) fn cols(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        let items = self.items(el, cx);
        if self.terminal() && items.len() == 2 {
            return self.panes(&items, cx.width);
        }
        if cx.width < 120 || items.len() != 2 {
            return self.blocks(&el.children, cx);
        }
        let third = cx.width / 3;
        let panes = items.iter().map(|(pane, c)| {
            let w = if pane.has_class("fix") { third } else { cx.width - third - 3 };
            (w, self.block(pane, &c.at(w)))
        });
        beside(panes.collect(), 3)
    }

    /// A plot: the chart of its class, with its axes.
    pub(super) fn plot(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        match el.class_of(&["vbars", "line", "scat", "hbars", "tl", "seg"]) {
            Some("hbars") => ranked(el, cx),
            Some("tl") => self.lanes(el, cx),
            Some("seg") => {
                let bar = el.find(&|e| e.tag == "svg");
                bar.map(|svg| vec![chart::strip(svg, cx.width.min(80))]).unwrap_or_default()
            }
            Some(kind) => {
                // Ticks label the scale; their count is not the plot resolution.
                let h = match self.surface {
                    super::Surface::Deck(rows) => rows,
                    _ if cx.mini => MINI,
                    _ => PLOT,
                };
                xy(el, cx, kind == "vbars", h)
            }
            None => self.blocks(&el.children, cx),
        }
    }

    /// A timeline: a lane a label and its marks, then the time axis.
    fn lanes(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        let name = |lane: &Element| lane.elements().find(|e| e.tag != "svg").map(Element::text);
        let lanes = el.elements().filter(|e| e.has_class("lane"));
        let label =
            lanes.filter_map(name).map(|t| t.trim().chars().count()).max().unwrap_or(0).min(20);
        let w = cx.width.saturating_sub(label + 1).clamp(8, 100);
        let gray = Style::fg(Color::Gray);
        let mut out = Vec::new();
        for (i, node) in el.children.iter().enumerate() {
            match node {
                Node::Element(row) if row.has_class("lane") => {
                    let text = name(row).unwrap_or_default();
                    let mut line = fit(vec![Span::new(text.trim(), cx.style)], label, false);
                    line.push(Span::plain(" "));
                    line.extend(
                        row.find(&|e| e.tag == "svg")
                            .map(|s| chart::strip(s, w))
                            .unwrap_or_default(),
                    );
                    out.push(line);
                }
                Node::Element(axis) if axis.has_class("xax") => {
                    let pad = Span::plain(" ".repeat(label + 1));
                    out.push(vec![pad, Span::new(spread(&labels(el, "xax"), w), gray)]);
                }
                _ => out.extend(self.flow(once((i, node)), cx)),
            }
        }
        out
    }

    /// A line of the log: time, seq and kind in columns, the detail beside
    /// them; one paragraph on a narrow page.
    pub(super) fn log_line(&mut self, el: &Element, cx: &Cx) -> Vec<Line> {
        let m = mark(el);
        let room = cx.narrow(1);
        let parts: Vec<(usize, &Node)> = el.children.iter().enumerate().collect();
        let timed = el.elements().next().is_some_and(|e| e.has_class("time"));
        let lines = if !timed {
            let mut c = room;
            c.pre = true;
            self.flow(parts.into_iter(), &c)
        } else if self.wide() {
            let two = el.elements().nth(3).is_some_and(|e| e.has_class("id"));
            let fixed: &[usize] = if two { &[9, 6, 23, 22] } else { &[9, 6, 23] };
            let split = parts.len().min(fixed.len());
            let (heads, detail) = parts.split_at(split);
            let mut cols = Vec::new();
            for (w, part) in fixed.iter().zip(heads) {
                let line = self.flow(once(*part), &room.at(*w)).into_iter().next();
                cols.push((*w, vec![clip(line.unwrap_or_default(), *w)]));
            }
            let rest = room.width.saturating_sub(fixed.iter().map(|w| w + 1).sum()).max(20);
            let mut c = room.at(rest);
            c.pre = true;
            cols.push((rest, self.flow(detail.iter().copied(), &c)));
            beside(cols, 1)
        } else {
            let mut c = room;
            c.gap = 2;
            self.flow(parts.into_iter(), &c)
        };
        indent(lines, &m, &m)
    }
}

/// A bar's row: its label, its `svg` and its value.
type Bar<'a> = (String, Option<&'a Element>, String);

/// Ranked bars: a row a label, its bar and its value.
fn ranked(el: &Element, cx: &Cx) -> Vec<Line> {
    let mut rows: Vec<Bar<'_>> = Vec::new();
    for e in el.elements() {
        let text = || e.text().trim().to_owned();
        match (e.tag.as_str(), rows.last_mut()) {
            ("svg", Some(row)) => row.1 = Some(e),
            (_, Some(row)) if e.has_class("num") => row.2 = text(),
            _ => rows.push((text(), None, String::new())),
        }
    }
    bars(&rows, cx)
}

/// The meters of one block: the labels in one column, each meter's value
/// (which the page has only in a tooltip) after it.
pub(super) fn meters(el: &Element, cx: &Cx) -> Vec<Line> {
    fn row(meter: &Element) -> Bar<'_> {
        let svg = meter.find(&|e| e.tag == "svg");
        let tip = svg.and_then(|s| s.find(&|e| e.tag == "title")).map(Element::text);
        let value =
            tip.as_deref().and_then(|t| t.rsplit(": ").next()).unwrap_or_default().to_owned();
        (meter.text().trim().to_owned(), svg, value)
    }
    let rows: Vec<Bar<'_>> = el.elements().filter(|e| e.has_class("meter")).map(row).collect();
    bars(&rows, cx)
}

fn bars(rows: &[Bar<'_>], cx: &Cx) -> Vec<Line> {
    let value = rows.iter().map(|r| r.2.chars().count()).max().unwrap_or(0);
    // On a narrow page the labels give way to the values, then both are cut.
    let room = cx.width.saturating_sub(value + 2 + 4).max(6);
    let label = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(0).min(24).min(room);
    let bar = cx.width.saturating_sub(label + value + 2).clamp(4, 50);
    let line = |(name, svg, n): &Bar<'_>| {
        let mut line = fit(vec![Span::new(name.as_str(), cx.style)], label, false);
        line.push(Span::plain(" "));
        line.extend(svg.map(|s| chart::strip(s, bar)).unwrap_or_default());
        line.push(Span::plain(" "));
        line.extend(fit(vec![Span::new(n.as_str(), cx.style)], value, true));
        clip(line, cx.width)
    };
    rows.iter().map(line).collect()
}

/// Columns, a line or a scatter: the y labels beside the plot, the x
/// labels under it.
fn xy(el: &Element, cx: &Cx, bars: bool, h: usize) -> Vec<Line> {
    let Some(svg) = el.elements().find(|e| e.tag == "svg") else {
        return Vec::new();
    };
    let gray = Style::fg(Color::Gray);
    let y = labels(el, "yax");
    let label = y.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let w = cx.width.saturating_sub(label + 1).clamp(8, 100);
    let body = if bars { chart::columns(svg, w, h) } else { chart::dots(svg, w, h) };
    let mut out: Vec<Line> = Vec::new();
    for (r, marks) in body.into_iter().enumerate() {
        // Label k of n stands at row k * (h - 1) / (n - 1).
        let at = |k: usize| k * (h - 1) / y.len().saturating_sub(1).max(1);
        let text = y.iter().enumerate().find(|(k, _)| at(*k) == r).map(|(_, t)| t.as_str());
        let mut line = fit(vec![Span::new(text.unwrap_or_default(), gray)], label, true);
        line.push(Span::plain(" "));
        line.extend(marks);
        out.push(line);
    }
    let x = labels(el, "xax");
    if !x.is_empty() {
        out.push(vec![Span::plain(" ".repeat(label + 1)), Span::new(spread(&x, w), gray)]);
    }
    out
}
